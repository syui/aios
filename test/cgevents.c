// cgroup v2 のファイルの知らせ (Linux の cgroup_file_notify と kernfs_notify): cgroup.events (populated と frozen) と
// pids.events / pids.events.local が変わると、
//   poll     開いた fd は、そのあと読む (位置 0 から) までは POLLPRI | POLLERR も (Linux の kernfs_generic_poll。ふだんは
//            DEFAULT_POLLMASK)。epoll の EPOLLPRI、select の exceptfds も同じ
//   inotify  そのファイルを見張っていれば IN_MODIFY、cgroup のディレクトリを見張っていれば名前つきの IN_MODIFY
//            (systemd は cgroup.events をこれで待つ)
// 知らせのないファイル (cgroup.procs など) は変わらない。知らせは 20 ms に 1 度にまとめられることがあるので、回数は出さない
// root で動かす (test/ldiff.sh --root cgevents)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/inotify.h>
#include <sys/mount.h>
#include <sys/select.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define CLONE_INTO_CGROUP 0x200000000ULL
struct clone_args {
  uint64_t flags, pidfd, child_tid, parent_tid, exit_signal, stack, stack_size, tls, set_tid, set_tid_size, cgroup;
};

static const char *M = "/tmp/cge";
static const char *M2 = "/tmp/cge2";

static char *path(const char *rel) {
  static char b[4][256];
  static int k;
  k = (k + 1) % 4;
  snprintf(b[k], sizeof b[k], "%s/%s", M, rel);
  return b[k];
}

static const char *wr(const char *rel, const char *s) {
  int fd = open(path(rel), O_WRONLY);
  if (fd < 0)
    return strerror(errno);
  ssize_t n = write(fd, s, strlen(s));
  int e = errno;
  close(fd);
  return n < 0 ? strerror(e) : "ok";
}

static void do_wr(const char *rel, const char *s) { printf("%-44s %s\n", rel, wr(rel, s)); }

static void mv(const char *rel, pid_t p) {
  char b[32], r[128];
  snprintf(b, sizeof b, "%d", p);
  snprintf(r, sizeof r, "%s/cgroup.procs", rel);
  printf("move to %-36s %s\n", rel, wr(r, b));
}

// 開いた fd の poll のビット (待つのは POLLPRI だけ。ms まで)
static void pl(const char *what, int fd, int ms) {
  struct pollfd p = {.fd = fd, .events = POLLPRI};
  int n = poll(&p, 1, ms);
  // 待つのは PRI だけでも、ふだんのビット (IN、OUT、RDNORM、WRNORM) は返る
  struct pollfd q = {.fd = fd, .events = POLLIN | POLLOUT | POLLPRI | POLLRDNORM | POLLWRNORM};
  poll(&q, 1, 0);
  printf("%-44s %s revents=0x%x\n", what, n > 0 ? "PRI" : "-", q.revents);
}

// 位置 0 から読み、行の数だけ出す (cgroup.procs: pid は出さない)
static void rdn(const char *what, int fd) {
  char b[256];
  ssize_t n = pread(fd, b, sizeof b - 1, 0);
  int lines = 0;
  for (ssize_t i = 0; i < n; i++)
    lines += b[i] == '\n';
  printf("%-44s %s%d lines\n", what, n < 0 ? "<error> " : "", lines);
}

// 位置 0 から読む (この fd の印を消す)
static void rd(const char *what, int fd) {
  char b[256];
  ssize_t n = pread(fd, b, sizeof b - 1, 0);
  if (n < 0) {
    printf("%-44s <%s>\n", what, strerror(errno));
    return;
  }
  b[n] = 0;
  for (char *c = b; *c; c++)
    if (*c == '\n')
      *c = '|';
  printf("%-44s %s\n", what, b);
}

// inotify の知らせ (ms まで待ち、少し待ってから読む)。重ならない形 (どの wd か、mask、名前) を名前の順に (届く順は
// そのときしだい: cgroup.procs に書いた IN_MODIFY と cgroup.events の知らせ)
static int ino, wd_file, wd_dir, wd_parent;
static void events(const char *what, int ms) {
  struct pollfd p = {.fd = ino, .events = POLLIN};
  char seen[16][96];
  int ns = 0;
  if (poll(&p, 1, ms) > 0) {
    usleep(50000);
    char buf[4096];
    ssize_t n;
    while ((n = read(ino, buf, sizeof buf)) > 0) {
      for (char *q = buf; q < buf + n;) {
        struct inotify_event *e = (void *)q;
        char one[96];
        snprintf(one, sizeof one, "%s:%s%s%s", e->wd == wd_file ? "file" : e->wd == wd_dir ? "dir" : e->wd == wd_parent ? "parent" : "?",
                 e->mask & IN_MODIFY ? "MODIFY" : "other", e->len ? ":" : "", e->len ? e->name : "");
        int dup = 0;
        for (int i = 0; i < ns; i++)
          dup |= !strcmp(seen[i], one);
        if (!dup && ns < 16)
          strcpy(seen[ns++], one);
        q += sizeof *e + e->len;
      }
    }
  }
  qsort(seen, ns, sizeof *seen, (int (*)(const void *, const void *))strcmp);
  printf("%-44s", what);
  if (!ns)
    printf(" none");
  for (int i = 0; i < ns; i++)
    printf(" %s", seen[i]);
  putchar('\n');
}

static pid_t sleeper(void) {
  fflush(stdout);
  pid_t p = fork();
  if (p == 0)
    for (;;)
      pause();
  return p;
}

static void reap(pid_t p) {
  kill(p, SIGKILL);
  waitpid(p, 0, 0);
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  if (getuid() != 0) {
    puts("run as root (test/ldiff.sh --root cgevents)");
    return 2;
  }
  mkdir(M, 0755);
  if (mount("none", M, "cgroup2", 0, 0) < 0) {
    printf("mount: %s\n", strerror(errno));
    return 1;
  }
  mkdir(path("a"), 0755);
  int e = open(path("a/cgroup.events"), O_RDONLY);
  int procs = open(path("a/cgroup.procs"), O_RDONLY);
  ino = inotify_init1(IN_NONBLOCK);
  wd_file = inotify_add_watch(ino, path("a/cgroup.events"), IN_MODIFY);
  wd_dir = inotify_add_watch(ino, path("a"), IN_MODIFY);

  puts("== populated");
  // 開いたばかりの fd は、位置 0 から読むまで PRI (Linux の kernfs: 開いたときの印は 0、ファイルの数は 1 から)。知らせの
  // ないファイルも
  pl("poll a/cgroup.events (fresh fd)", e, 0);
  pl("poll a/cgroup.procs (fresh fd)", procs, 0);
  rd("read", e);
  rdn("read cgroup.procs", procs);
  pl("poll a/cgroup.events after read", e, 0);
  pl("poll a/cgroup.procs after read", procs, 0);
  pid_t s = sleeper();
  mv("a", s);
  pl("poll a/cgroup.events", e, 1000);
  pl("poll a/cgroup.events again (not read)", e, 0);
  pl("poll a/cgroup.procs (no notify)", procs, 0);
  rdn("read cgroup.procs", procs);
  events("inotify", 1000);
  rd("read", e);
  pl("poll after read", e, 0);
  reap(s);
  pl("poll after the last one left", e, 1000);
  events("inotify", 1000);
  rd("read", e);
  pl("poll after read", e, 0);
  // 終わりで読んでも (位置 0 でなければ) 消えない (Linux の seq_file は位置 0 でしか中身を作らない)
  {
    char b[64];
    lseek(e, 0, SEEK_SET);
    ssize_t r0 = read(e, b, sizeof b);
    s = sleeper();
    mv("a", s);
    pl("poll a/cgroup.events", e, 1000);
    ssize_t r1 = read(e, b, sizeof b);
    printf("%-44s %zd then %zd\n", "read, read at the end", r0, r1);
    pl("poll after read at the end", e, 0);
    rd("read", e);
    pl("poll after read", e, 0);
    reap(s);
    pl("poll a/cgroup.events", e, 1000);
    rd("read", e);
    events("inotify", 1000);
  }
  // 新しく開いた fd は、開いたときのものを知っている
  int e2 = open(path("a/cgroup.events"), O_RDONLY);
  pl("poll a fresh fd", e2, 0);
  rd("read (fd 2)", e2);

  puts("== epoll and select");
  int ep = epoll_create1(0);
  struct epoll_event ev = {.events = EPOLLPRI};
  printf("%-44s %s\n", "epoll_ctl EPOLLPRI", epoll_ctl(ep, EPOLL_CTL_ADD, e2, &ev) < 0 ? strerror(errno) : "ok");
  struct epoll_event got;
  printf("%-44s %d\n", "epoll_wait (nothing)", epoll_wait(ep, &got, 1, 0));
  rd("read", e);
  events("inotify", 300);
  s = sleeper();
  mv("a", s);
  int n = epoll_wait(ep, &got, 1, 1000);
  printf("%-44s %d 0x%x\n", "epoll_wait after move", n, n > 0 ? got.events : 0);
  fd_set ex;
  FD_ZERO(&ex);
  FD_SET(e2, &ex);
  struct timeval tv = {1, 0};
  n = select(e2 + 1, 0, 0, &ex, &tv);
  printf("%-44s %d %s\n", "select exceptfds", n, FD_ISSET(e2, &ex) ? "set" : "-");
  rd("read (fd 2)", e2);
  printf("%-44s %d\n", "epoll_wait after read", epoll_wait(ep, &got, 1, 0));
  rd("read", e);
  events("inotify", 1000);

  puts("== frozen");
  do_wr("a/cgroup.freeze", "1");
  pl("poll a/cgroup.events", e, 1000);
  rd("read", e);
  events("inotify", 1000);
  do_wr("a/cgroup.freeze", "0");
  pl("poll a/cgroup.events", e, 1000);
  rd("read", e);
  events("inotify", 1000);
  reap(s);
  pl("poll a/cgroup.events", e, 1000);
  rd("read", e);
  events("inotify", 1000);
  // 空の cgroup も凍る
  do_wr("a/cgroup.freeze", "1");
  pl("poll (empty, freeze)", e, 1000);
  rd("read", e);
  do_wr("a/cgroup.freeze", "0");
  pl("poll (empty, thaw)", e, 1000);
  rd("read", e);
  events("inotify", 1000);

  puts("== parent");
  // 子に入ると、親の populated も変わる
  mkdir(path("a/b"), 0755);
  int eb = open(path("a/b/cgroup.events"), O_RDONLY);
  rd("read a/b (fresh)", eb);
  wd_parent = inotify_add_watch(ino, path("a"), IN_MODIFY);
  s = sleeper();
  mv("a/b", s);
  pl("poll a/cgroup.events", e, 1000);
  pl("poll a/b/cgroup.events", eb, 1000);
  rd("read a", e);
  rd("read a/b", eb);
  events("inotify (a)", 1000);
  // 子どうしで動いても、親は populated のまま (知らせない)
  mkdir(path("a/c"), 0755);
  mv("a/c", s);
  pl("poll a/cgroup.events", e, 300);
  pl("poll a/b/cgroup.events", eb, 1000);
  rd("read a/b", eb);
  events("inotify (a)", 300);
  // 親を凍らせると、子も凍る
  do_wr("a/cgroup.freeze", "1");
  pl("poll a/cgroup.events", e, 1000);
  pl("poll a/b/cgroup.events (empty child)", eb, 1000);
  rd("read a", e);
  rd("read a/b", eb);
  do_wr("a/cgroup.freeze", "0");
  pl("poll a/cgroup.events", e, 1000);
  rd("read a", e);
  rd("read a/b", eb);
  reap(s);
  pl("poll a/cgroup.events", e, 1000);
  rd("read a", e);
  events("inotify (a)", 1000);
  // fork と exit: 子が生まれても、親がいれば変わらない。いなくなると変わる
  s = sleeper();
  mv("a/b", s);
  usleep(100000);
  rd("read a", e);
  rd("read a/b", eb);
  {
    // もう 1 つ入れて、それが終わっても: a/b は populated のまま
    int pfd[2];
    pipe(pfd);
    fflush(stdout);
    pid_t k = fork();
    if (k == 0) {
      char c;
      read(pfd[0], &c, 1);
      _exit(0);
    }
    mv("a/b", k);
    pl("poll a/b after a 2nd one joined", eb, 300);
    write(pfd[1], "x", 1);
    waitpid(k, 0, 0);
    pl("poll a/b after it exited", eb, 300);
  }
  reap(s);
  pl("poll a/b after the last exited", eb, 1000);
  rd("read a/b", eb);
  events("inotify", 1000);

  puts("== pids.events");
  do_wr("cgroup.subtree_control", "+pids");
  do_wr("a/cgroup.subtree_control", "+pids");
  mkdir(path("a/p"), 0755);
  do_wr("a/p/pids.max", "0");
  int pe = open(path("a/p/pids.events"), O_RDONLY);
  int pl_ = open(path("a/p/pids.events.local"), O_RDONLY);
  int ae = open(path("a/pids.events"), O_RDONLY);
  int al = open(path("a/pids.events.local"), O_RDONLY);
  int pd = open(path("a/p"), O_RDONLY | O_DIRECTORY);
  pl("poll a/p/pids.events (fresh fd)", pe, 0);
  rd("read a/p/pids.events", pe);
  rd("read a/p/pids.events.local", pl_);
  rd("read a/pids.events", ae);
  rd("read a/pids.events.local", al);
  rd("read a", e);
  pl("poll a/p/pids.events after read", pe, 0);
  struct clone_args ca = {.flags = CLONE_INTO_CGROUP, .exit_signal = SIGCHLD, .cgroup = (uint64_t)pd};
  fflush(stdout);
  long c = syscall(SYS_clone3, &ca, sizeof ca);
  if (c == 0)
    _exit(0);
  if (c > 0)
    waitpid(c, 0, 0);
  printf("%-44s %s\n", "clone3 into a/p (pids.max 0)", c < 0 ? strerror(errno) : "ok");
  pl("poll a/p/pids.events", pe, 1000);
  pl("poll a/p/pids.events.local", pl_, 300);
  pl("poll a/pids.events", ae, 300);
  pl("poll a/pids.events.local", al, 300);
  pl("poll a/cgroup.events (no change)", e, 0);
  rd("read a/p/pids.events", pe);
  rd("read a/p/pids.events.local", pl_);
  rd("read a/pids.events", ae);
  rd("read a/pids.events.local", al);
  // 上 (a) の上限でしくじる: a/p の events は変わらない
  do_wr("a/p/pids.max", "max");
  do_wr("a/pids.max", "0");
  fflush(stdout);
  c = syscall(SYS_clone3, &ca, sizeof ca);
  if (c == 0)
    _exit(0);
  if (c > 0)
    waitpid(c, 0, 0);
  printf("%-44s %s\n", "clone3 into a/p (a/pids.max 0)", c < 0 ? strerror(errno) : "ok");
  pl("poll a/p/pids.events", pe, 300);
  pl("poll a/p/pids.events.local", pl_, 300);
  pl("poll a/pids.events", ae, 1000);
  pl("poll a/pids.events.local", al, 300);
  rd("read a/p/pids.events", pe);
  rd("read a/p/pids.events.local", pl_);
  rd("read a/pids.events", ae);
  rd("read a/pids.events.local", al);
  // pids_localevents: fork にしくじった a/p のもの
  mkdir(M2, 0755);
  printf("%-44s %s\n", "mount pids_localevents", mount("none", M2, "cgroup2", 0, "pids_localevents") < 0 ? strerror(errno) : "ok");
  fflush(stdout);
  c = syscall(SYS_clone3, &ca, sizeof ca);
  if (c == 0)
    _exit(0);
  if (c > 0)
    waitpid(c, 0, 0);
  printf("%-44s %s\n", "clone3 into a/p (local)", c < 0 ? strerror(errno) : "ok");
  pl("poll a/p/pids.events", pe, 300);
  pl("poll a/p/pids.events.local", pl_, 300);
  pl("poll a/pids.events", ae, 300);
  pl("poll a/pids.events.local", al, 300);
  rd("read a/p/pids.events", pe);
  rd("read a/p/pids.events.local", pl_);
  umount(M2);
  mount("none", M2, "cgroup2", 0, 0);
  umount(M2);
  rmdir(M2);
  do_wr("a/pids.max", "max");

  puts("== cleanup");
  close(pd);
  close(pe);
  close(pl_);
  close(ae);
  close(al);
  close(eb);
  close(ep);
  close(e2);
  close(e);
  close(procs);
  close(ino);
  rmdir(path("a/p"));
  rmdir(path("a/c"));
  rmdir(path("a/b"));
  do_wr("a/cgroup.subtree_control", "-pids");
  rmdir(path("a"));
  do_wr("cgroup.subtree_control", "-pids");
  printf("%-44s %s\n", "umount", umount(M) < 0 ? strerror(errno) : "ok");
  rmdir(M);
  return 0;
}
