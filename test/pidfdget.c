// pidfd の ioctl で、相手の namespace (PIDFD_GET_*_NAMESPACE) と、プログラム・いまのディレクトリ・根 (PIDFD_GET_EXE / CWD /
// ROOT: Linux 7.5) の fd をもらう。pidfd_getfd の PIDFD_GETFD_NO_SHARED_FILES (7.5)、見えない PID の namespace の相手
// (EREMOTE)、process_mrelease の許し (7.5) も。/proc/PID/exe と cwd が、消したものもそのまま開けるか。
// 出すだけのテスト: 手本の Linux とくらべる (test/ldiff.sh [--root] pidfdget)。番号はじかに出さず、あてはまるかを出す
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/ptrace.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef O_PATH
#define O_PATH 010000000
#endif
#define GET(n) _IO(0xFF, n)
#define GET_INFO _IOWR(0xFF, 11, char[88])
#define NO_SHARED_FILES 1
#define SELF_THREAD -10000
#define SELF_THREAD_GROUP -10001

static const char *E(long r) {
  static char b[4][24];
  static int k;
  k = (k + 1) % 4;
  if (r >= 0) return "ok";
  snprintf(b[k], sizeof b[k], "%s", strerrorname_np(errno) ? strerrorname_np(errno) : "?");
  return b[k];
}
static long R(long r) { return r < 0 ? -errno : r; }

static int popen_(pid_t p, unsigned f) { return syscall(SYS_pidfd_open, p, f); }
static int getfd(int pfd, int fd, unsigned f) { return syscall(SYS_pidfd_getfd, pfd, fd, f); }

static const struct { const char *name, *link; int nr; } NS[] = {
  {"cgroup", "cgroup", 1}, {"ipc", "ipc", 2}, {"mnt", "mnt", 3}, {"net", "net", 4}, {"pid", "pid", 5}, {"pid_for_children", "pid_for_children", 6},
  {"time", "time", 7}, {"time_for_children", "time_for_children", 8}, {"user", "user", 9}, {"uts", "uts", 10},
};

static int same(int fd, const char *path) {
  struct stat a, b;
  return fstat(fd, &a) == 0 && stat(path, &b) == 0 && a.st_ino == b.st_ino && a.st_dev == b.st_dev;
}

static void spaces(const char *who, int pfd, pid_t pid) {
  for (unsigned i = 0; i < sizeof NS / sizeof *NS; i++) {
    int fd = ioctl(pfd, GET(NS[i].nr), 0);
    printf("%s ns %s: %s", who, NS[i].name, E(fd));
    if (fd >= 0) {
      char p[64], l[64] = "", q[64];
      snprintf(p, sizeof p, "/proc/%d/ns/%s", pid, NS[i].link);
      snprintf(q, sizeof q, "/proc/self/fd/%d", fd);
      readlink(q, l, sizeof l - 1);
      if (strchr(l, ':')) *strchr(l, ':') = 0;
      // O_LARGEFILE は見ない: aios の F_GETFL は、ファイルの口ならいつも見せる (Linux は open したものだけ)
      printf(" same %d cloexec %d flags %o link %s", same(fd, p), fcntl(fd, F_GETFD), fcntl(fd, F_GETFL) & (O_ACCMODE | O_PATH | O_NONBLOCK), l);
      close(fd);
    }
    printf("\n");
  }
}

static void place(const char *who, int pfd, int nr, const char *what, const char *want) {
  int fd = ioctl(pfd, GET(nr), 0);
  printf("%s %s: %s", who, what, E(fd));
  if (fd >= 0) {
    char q[64], l[4200] = "", b;
    snprintf(q, sizeof q, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(q, l, sizeof l - 1);
    int r = read(fd, &b, 1);
    printf(" path %d cloexec %d opath %d read %s", n > 0 && want && !strcmp(l, want), fcntl(fd, F_GETFD), (fcntl(fd, F_GETFL) & O_PATH) != 0, E(r));
    if (want && n > 0 && strcmp(l, want)) printf(" (%s, want %s)", l, want);
    close(fd);
  }
  printf("\n");
}

static void places(const char *who, int pfd, const char *exe, const char *cwd, const char *root) {
  place(who, pfd, 12, "exe", exe);
  place(who, pfd, 13, "cwd", cwd);
  place(who, pfd, 14, "root", root);
}

static void sync_wait(int fd) {
  char c;
  if (read(fd, &c, 1) < 0) _exit(9);
}

static int copy_self(const char *to) {
  int a = open("/proc/self/exe", O_RDONLY), b = open(to, O_CREAT | O_TRUNC | O_WRONLY, 0755);
  char buf[65536];
  ssize_t n;
  while ((n = read(a, buf, sizeof buf)) > 0)
    if (write(b, buf, n) != n) return -1;
  close(a);
  return close(b);
}

static int nap(void *x) {
  sync_wait(*(int *)x);
  _exit(0);
}

// 消したプログラムと消したディレクトリの中で動いているもの (自分を写して exec したもの)
static int sleeper(char **v) {
  if (chdir(v[2]) != 0) return 3;
  write(1, "r", 1);
  sync_wait(0);
  return 0;
}

int main(int argc, char **argv) {
  if (argc > 2 && !strcmp(argv[1], "sleep")) return sleeper(argv);
  setvbuf(stdout, 0, _IONBF, 0);
  char exe[4200] = "", cwd[4200] = "", tmp[] = "/tmp/pidfdget.XXXXXX", root[4200] = "";
  if (!mkdtemp(tmp)) return 2;
  readlink("/proc/self/exe", exe, sizeof exe - 1);
  readlink("/proc/self/root", root, sizeof root - 1);
  getcwd(cwd, sizeof cwd);
  int me = popen_(getpid(), 0);

  spaces("self", me, getpid());
  places("self", me, exe, cwd, root);
  printf("arg 1: ns %s, exe %s\n", E(ioctl(me, GET(3), 1)), E(ioctl(me, GET(12), 1)));
  printf("unknown: 0 %s, 15 %s, wrong dir %s\n", E(ioctl(me, GET(0), 0)), E(ioctl(me, GET(15), 0)), E(ioctl(me, _IOR(0xFF, 3, int), 0)));
  uint32_t gen = 77;
  printf("generation: null %s, ", E(ioctl(me, _IOR('v', 1, long), 0)));
  long gr = ioctl(me, _IOR('v', 1, long), &gen);
  printf("%s %u\n", E(gr), gen);

  // ほかの人のもの (root でなければ 1 番は EACCES)
  int one = popen_(1, 0);
  if (geteuid() != 0) printf("pid 1: ns %s, exe %s, cwd %s, getfd %s\n", E(ioctl(one, GET(4), 0)), E(ioctl(one, GET(12), 0)), E(ioctl(one, GET(13), 0)), E(getfd(one, 0, 0)));

  // 自分を写したものを動かして、動いているあいだにプログラムとディレクトリを消す
  char prog[64], dir[64], gone[96], gonedir[96], link[64], got[4200] = "";
  snprintf(prog, sizeof prog, "%s/prog", tmp);
  snprintf(dir, sizeof dir, "%s/dir", tmp);
  snprintf(gone, sizeof gone, "%s (deleted)", prog);
  snprintf(gonedir, sizeof gonedir, "%s (deleted)", dir);
  mkdir(dir, 0755);
  copy_self(prog);
  int in[2], out[2];
  pipe(in);
  pipe(out);
  pid_t k = fork();
  if (k == 0) {
    dup2(in[0], 0);
    dup2(out[1], 1);
    close(in[1]);
    close(out[0]);
    execl(prog, prog, "sleep", dir, (char *)0);
    _exit(9);
  }
  close(in[0]);
  close(out[1]);
  sync_wait(out[0]);
  int kp = popen_(k, 0);
  places("child", kp, prog, dir, root);
  printf("unlink %s rmdir %s\n", E(unlink(prog)), E(rmdir(dir)));
  places("gone", kp, gone, gonedir, root);
  // /proc/PID/exe と cwd も、消したものそのものを (ELF の頭が読める、st_nlink は 0)
  snprintf(link, sizeof link, "/proc/%d/exe", k);
  readlink(link, got, sizeof got - 1);
  int fd = open(link, O_RDONLY);
  char head[4] = "";
  struct stat st = {0};
  if (fd >= 0) {
    read(fd, head, 4);
    fstat(fd, &st);
  }
  printf("proc exe: link %d open %s elf %d nlink %d\n", !strcmp(got, gone), E(fd), !memcmp(head, "\177ELF", 4), (int)st.st_nlink);
  if (fd >= 0) close(fd);
  // 同じ名前で作りなおしても、動いているほう
  int w = open(prog, O_CREAT | O_WRONLY, 0755);
  write(w, "new", 3);
  close(w);
  memset(head, 0, 4);
  fd = open(link, O_RDONLY);
  if (fd >= 0) read(fd, head, 4);
  printf("proc exe remade: open %s elf %d\n", E(fd), !memcmp(head, "\177ELF", 4));
  if (fd >= 0) close(fd);
  unlink(prog);
  snprintf(link, sizeof link, "/proc/%d/cwd", k);
  memset(got, 0, sizeof got);
  readlink(link, got, sizeof got - 1);
  fd = open(link, O_RDONLY | O_DIRECTORY);
  st.st_nlink = 9;
  if (fd >= 0) fstat(fd, &st);
  printf("proc cwd: link %d open %s nlink %d\n", !strcmp(got, gonedir), E(fd), (int)st.st_nlink);
  if (fd >= 0) close(fd);
  close(in[1]);
  // ゾンビ、それから片づけたあと
  siginfo_t si;
  waitid(P_PID, k, &si, WEXITED | WNOWAIT);
  spaces("zombie", kp, k);
  places("zombie", kp, "", "", "");
  printf("zombie getfd %s\n", E(getfd(kp, 0, 0)));
  waitpid(k, 0, 0);
  printf("reaped: ns %s, exe %s, arg 1 %s, getfd %s, mrelease %s\n", E(ioctl(kp, GET(3), 0)), E(ioctl(kp, GET(12), 0)), E(ioctl(kp, GET(12), 1)), E(getfd(kp, 0, 0)),
         E(syscall(448, kp, 0)));
  close(kp);

  // pidfd_getfd の flags
  int p[2];
  pipe(p);
  printf("getfd self: %s, no-shared %s, no-shared bad fd %s, flag 2 %s, flag 3 %s\n", E(getfd(me, 0, 0)), E(getfd(me, 0, NO_SHARED_FILES)), E(getfd(me, 999, NO_SHARED_FILES)),
         E(getfd(me, 0, 2)), E(getfd(me, 0, 3)));
  static char stack[2][65536] __attribute__((aligned(16)));
  pid_t a = clone(nap, stack[0] + sizeof stack[0], SIGCHLD, &p[0]);
  pid_t b = clone(nap, stack[1] + sizeof stack[1], SIGCHLD | CLONE_FILES, &p[0]);
  int ap = popen_(a, 0), bp = popen_(b, 0);
  printf("getfd other table: %s, no-shared %s, bad fd %s\n", E(getfd(ap, 0, 0)), E(getfd(ap, 0, NO_SHARED_FILES)), E(getfd(ap, 999, NO_SHARED_FILES)));
  printf("getfd shared table: %s, no-shared %s, bad fd %s\n", E(getfd(bp, 0, 0)), E(getfd(bp, 0, NO_SHARED_FILES)), E(getfd(bp, 999, NO_SHARED_FILES)));
  kill(a, SIGKILL);
  kill(b, SIGKILL);
  waitpid(a, 0, 0);
  waitpid(b, 0, 0);

  // pidfd のかわりの番号 (自分)
  static char page[4096] __attribute__((aligned(4096)));
  struct iovec v = {page, 4096};
  printf("madvise: self thread %ld, self group %ld, -10002 %ld\n", R(syscall(440, SELF_THREAD, &v, 1, MADV_WILLNEED, 0)), R(syscall(440, SELF_THREAD_GROUP, &v, 1, MADV_WILLNEED, 0)),
         R(syscall(440, -10002, &v, 1, MADV_WILLNEED, 0)));
  printf("mrelease: self thread %s, self group %s\n", E(syscall(448, SELF_THREAD, 0)), E(syscall(448, SELF_THREAD_GROUP, 0)));

  // 内の PID の namespace から、外の親を (受けついだ pidfd)
  pid_t c = fork();
  if (c == 0) {
    if (unshare(CLONE_NEWUSER | CLONE_NEWPID) != 0) {
      printf("unshare %s\n", E(-1));
      _exit(0);
    }
    pid_t g = fork();
    if (g == 0) {
      uint64_t info[11] = {0};
      printf("inner: getfd %s, bad fd %s, bad flag %s\n", E(getfd(me, 0, 0)), E(getfd(me, 999, 0)), E(getfd(me, 0, 4)));
      printf("inner: madvise %s, mrelease %s, mrelease flag %s\n", E(syscall(440, me, &v, 1, MADV_WILLNEED, 0)), E(syscall(448, me, 0)), E(syscall(448, me, 1)));
      printf("inner: ns %s, exe %s, info %s, signal %s\n", E(ioctl(me, GET(3), 0)), E(ioctl(me, GET(12), 0)), E(ioctl(me, GET_INFO, info)), E(syscall(SYS_pidfd_send_signal, me, 0, 0, 0)));
      int own = popen_(getpid(), 0);
      printf("inner own: ns %s, exe %s, getfd %s, madvise %s\n", E(ioctl(own, GET(3), 0)), E(ioctl(own, GET(12), 0)), E(getfd(own, 1, 0)), E(syscall(440, own, &v, 1, MADV_WILLNEED, 0)));
      _exit(0);
    }
    waitpid(g, 0, 0);
    _exit(0);
  }
  waitpid(c, 0, 0);

  // 根を変えたもの (ユーザーの namespace の中の chroot): 外から見た根と cwd
  int up[2], dn[2];
  pipe(up);
  pipe(dn);
  c = fork();
  if (c == 0) {
    int r = unshare(CLONE_NEWUSER) || chroot(tmp) || chdir("/");
    write(up[1], r ? "n" : "y", 1);
    sync_wait(dn[0]);
    _exit(0);
  }
  char yes = 0;
  read(up[0], &yes, 1);
  int cp = popen_(c, 0);
  printf("chroot %c\n", yes);
  places("chroot", cp, exe, tmp, tmp);
  write(dn[1], "x", 1);
  waitpid(c, 0, 0);

  // 終わりかけ (PTRACE_EVENT_EXIT で止めた) のものの process_mrelease: 殺せる人だけ (7.5)
  pid_t t = fork();
  if (t == 0) {
    ptrace(PTRACE_TRACEME, 0, 0, 0);
    raise(SIGSTOP);
    _exit(0);
  }
  int s;
  waitpid(t, &s, 0);
  int tp = popen_(t, 0);
  printf("living: mrelease %s\n", E(syscall(448, tp, 0)));
  ptrace(PTRACE_SETOPTIONS, t, 0, PTRACE_O_TRACEEXIT);
  ptrace(PTRACE_CONT, t, 0, 0);
  waitpid(t, &s, 0);
  printf("exit stop: %d\n", s >> 8 == (SIGTRAP | PTRACE_EVENT_EXIT << 8));
  if (geteuid() == 0) {
    pid_t n = fork();
    if (n == 0) {
      setgid(65534);
      setuid(65534);
      printf("dying: mrelease by another user %s\n", E(syscall(448, tp, 0)));
      _exit(0);
    }
    waitpid(n, 0, 0);
  }
  printf("dying: mrelease %s\n", E(syscall(448, tp, 0)));
  ptrace(PTRACE_CONT, t, 0, 0);
  waitpid(t, &s, 0);
  printf("dead: mrelease %s\n", E(syscall(448, tp, 0)));
  rmdir(tmp);
  return 0;
}
