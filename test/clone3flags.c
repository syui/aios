// clone3 の印 (Linux 7.4 の copy_process と clone3_args_valid): 知らない印と、いっしょにできない印は EINVAL。
// CLONE_AUTOREAP (ひとりでに片づき、親に知らせない)、CLONE_NNP (no_new_privs の子)、CLONE_PIDFD_AUTOKILL (pidfd を閉じると終わる)、
// CLONE_CLEAR_SIGHAND (ハンドラを既定に)、CLONE_EMPTY_MNTNS と unshare の UNSHARE_EMPTY_MNTNS (根のマウントだけ)
// test/ldiff.sh --root clone3flags で Linux とくらべる。CI (vm-ctests) では、want とちがえば 1
// gcc -O2 -static -o clone3flags test/clone3flags.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define CLEAR_SIGHAND (1ULL << 32)
#define AUTOREAP (1ULL << 34)
#define NNP (1ULL << 35)
#define AUTOKILL (1ULL << 36)
#define EMPTY_MNTNS (1ULL << 37)
#define UNSHARE_EMPTY 0x00100000

static int bad;
static const char *at;
__attribute__((format(printf, 2, 3))) static void T(const char *want, const char *f, ...) {
  char g[300];
  va_list a;
  va_start(a, f);
  vsnprintf(g, sizeof g, f, a);
  va_end(a);
  int ok = !strcmp(g, want);
  printf("%s: %s", at, g);
  if (!ok) printf("  <- want %s", want), bad++;
  puts("");
  fflush(stdout);
}

struct args {
  uint64_t flags, pidfd, child_tid, parent_tid, exit_signal, stack, stack_size, tls, set_tid, set_tid_size, cgroup;
};
static int pidfd = -1;
static long c3(uint64_t flags, int sig) {
  struct args a = {.flags = flags, .exit_signal = sig, .pidfd = (uintptr_t)&pidfd};
  long r = syscall(SYS_clone3, &a, sizeof a);
  return r < 0 ? -errno : r;
}
static const char *name(long e) {
  static char b[20];
  if (e == -EINVAL) return "EINVAL";
  if (e == -EPERM) return "EPERM";
  if (e == -ECHILD) return "ECHILD";
  if (e == -ESRCH) return "ESRCH";
  if (e > 0) return "a child";
  snprintf(b, sizeof b, "%ld", e);
  return b;
}
// できてはいけない組。できてしまえば片づける
static void refuse(const char *what, uint64_t flags, int sig) {
  at = what;
  long r = c3(flags, sig);
  if (!r) _exit(0);
  T("EINVAL", "%s", name(r));
  if (r > 0) waitpid(r, 0, __WALL);
}

static volatile int chld;
static void onchld(int s) { chld++; }
static void onusr(int s) {}
static int status_line(const char *key) {
  char b[4096], *p;
  int fd = open("/proc/self/status", O_RDONLY), n = read(fd, b, sizeof b - 1);
  close(fd);
  b[n > 0 ? n : 0] = 0;
  p = strstr(b, key);
  return p ? atoi(p + strlen(key)) : -1;
}
static int gone(int fd, int ms) {
  struct pollfd p = {fd, POLLIN};
  return poll(&p, 1, ms) == 1;
}
static int mounts(void) {
  char b[8192];
  int fd = open("/proc/self/mountinfo", O_RDONLY), n = 0, r;
  if (fd < 0) return -errno;
  while ((r = read(fd, b, sizeof b)) > 0)
    for (int i = 0; i < r; i++) n += b[i] == '\n';
  close(fd);
  return n;
}
static const char *how(long pid) {
  static char b[40];
  int st;
  if (waitpid(pid, &st, __WALL) != pid) return name(-errno);
  if (WIFEXITED(st)) snprintf(b, sizeof b, "exit %d", WEXITSTATUS(st));
  else snprintf(b, sizeof b, "signal %d", WTERMSIG(st));
  return b;
}

static void reap(void) {
  int st;
  signal(SIGCHLD, onchld);
  at = "autoreap: wait";
  long p = c3(AUTOREAP | CLONE_PIDFD, 0);
  if (!p) usleep(100000), _exit(3);
  long r = waitpid(p, &st, __WALL);
  T("ECHILD", "%s", name(r < 0 ? -errno : r));
  at = "autoreap: the pidfd sees the end";
  T("1", "%d", gone(pidfd, 5000));
  at = "autoreap: signals to the parent";
  T("0", "%d", chld);
  // pidfd に終わりが見えてから、番号が消えるまでに少し (exit_notify のあとの release_task)
  at = "autoreap: kill after the end";
  for (int i = 0; i < 2000 && !kill(p, 0); i++) usleep(1000);
  T("ESRCH", "%s", name(kill(p, 0) ? -errno : 0));
  close(pidfd);

  // exec しても、親を起こさない。wait は、ほかの子がいればそれを
  at = "autoreap: after exec";
  p = c3(AUTOREAP | CLONE_PIDFD, 0);
  if (!p) execlp("true", "true", (char *)0), _exit(1);
  gone(pidfd, 5000);
  close(pidfd);
  r = waitpid(-1, &st, __WALL);
  T("ECHILD 0", "%s %d", name(r < 0 ? -errno : r), chld);

  // ひとりでに片づくものは兄弟を作れない (自分の子はふつう)
  at = "autoreap: a sibling, a child";
  int up[2];
  char b[64] = "";
  pipe(up);
  p = c3(AUTOREAP, 0);
  if (!p) {
    long s = c3(CLONE_PARENT, 0);
    if (!s) _exit(0);
    long c = c3(0, SIGCHLD);
    if (!c) _exit(7);
    int n = snprintf(b, sizeof b, "%s", name(s));
    n += snprintf(b + n, sizeof b - n, " %s", how(c));
    write(up[1], b, n);
    _exit(0);
  }
  close(up[1]);
  read(up[0], b, sizeof b - 1);
  close(up[0]);
  T("EINVAL exit 7", "%s", b);

  // tracer がいれば、tracer が wait してから
  at = "autoreap: traced by the parent";
  p = c3(AUTOREAP, 0);
  if (!p) { ptrace(PTRACE_TRACEME, 0, 0, 0); _exit(9); }
  T("exit 9", "%s", how(p));
  signal(SIGCHLD, SIG_DFL);
}

static void nnp(void) {
  at = "nnp";
  int before = prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0);
  long p = c3(NNP, SIGCHLD);
  if (!p) _exit(prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) * 10 + status_line("NoNewPrivs:"));
  char got[40];
  snprintf(got, sizeof got, "%s", how(p));
  T("0 exit 11 0", "%d %s %d", before, got, prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0));
}

static void autokill(void) {
  at = "autokill: close";
  int up[2];
  char c;
  pipe(up);
  long p = c3(AUTOREAP | AUTOKILL | NNP | CLONE_PIDFD, 0);
  if (!p) {
    close(up[0]);
    for (;;) pause();
  }
  close(up[1]);
  int other = syscall(SYS_pidfd_open, p, 0), copy = dup(pidfd);
  int fl = fcntl(pidfd, F_GETFL);
  close(pidfd);
  int early = gone(other, 100);
  close(copy);
  int late = gone(other, 5000);
  T("0 1 0", "%d %d %d", early, late, (int)read(up[0], &c, 1));
  close(up[0]);
  at = "autokill: F_GETFL has O_TRUNC, not in pidfd_open";
  T("1 0", "%d %d", !!(fl & O_TRUNC), !!(fcntl(other, F_GETFL) & O_TRUNC));
  at = "autokill: the other pidfd's info";
  close(other);
  // 作った人が終われば (口がみな閉じるので) 終わる
  pipe(up);
  at = "autokill: the parent ends";
  p = c3(0, SIGCHLD);
  if (!p) {
    long k = c3(AUTOREAP | AUTOKILL | NNP | CLONE_PIDFD, 0);
    if (!k) for (;;) pause();
    write(up[1], &k, sizeof k);
    _exit(0);
  }
  long k = 0;
  close(up[1]);
  how(p);
  read(up[0], &k, sizeof k);
  struct pollfd pf = {up[0], POLLIN};
  T("1 1 0", "%d %d %d", k > 0, poll(&pf, 1, 5000), (int)read(up[0], &c, 1));
  close(up[0]);
  at = "autokill: without nnp, not root";
  p = c3(0, SIGCHLD);
  if (!p) {
    if (!getuid() && (setgroups(0, 0) || setgid(1000) || setuid(1000))) _exit(2);
    long q = c3(AUTOREAP | AUTOKILL | CLONE_PIDFD, 0);
    if (!q) _exit(0);
    _exit(q == -EPERM ? 0 : 1);
  }
  T("exit 0", "%s", how(p));
}

static void sighand(void) {
  at = "clear_sighand";
  struct sigaction u = {.sa_handler = onusr, .sa_flags = SA_RESTART}, i = {.sa_handler = SIG_IGN, .sa_flags = SA_RESTART};
  sigaddset(&u.sa_mask, SIGHUP);
  i.sa_mask = u.sa_mask;
  sigaction(SIGUSR1, &u, 0);
  sigaction(SIGUSR2, &i, 0);
  long p = c3(CLEAR_SIGHAND, SIGCHLD);
  if (!p) {
    struct sigaction a, b;
    sigaction(SIGUSR1, 0, &a);
    sigaction(SIGUSR2, 0, &b);
    printf("  child: usr1 %s mask %d flags %d, usr2 %s mask %d flags %d\n", a.sa_handler == SIG_DFL ? "default" : "handler", sigismember(&a.sa_mask, SIGHUP),
           !!(a.sa_flags & SA_RESTART), b.sa_handler == SIG_IGN ? "ignored" : "not ignored", sigismember(&b.sa_mask, SIGHUP), !!(b.sa_flags & SA_RESTART));
    fflush(stdout);
    _exit(a.sa_handler != SIG_DFL || b.sa_handler != SIG_IGN || sigismember(&a.sa_mask, SIGHUP) || sigismember(&b.sa_mask, SIGHUP) || (a.sa_flags | b.sa_flags) & SA_RESTART);
  }
  T("exit 0", "%s", how(p));
  sigaction(SIGUSR1, 0, &u);
  at = "clear_sighand: the parent keeps its own";
  T("1", "%d", u.sa_handler == onusr);
  signal(SIGUSR1, SIG_DFL);
  signal(SIGUSR2, SIG_DFL);
}

static void empty(void) {
  if (getuid()) return;
  if (chdir("/tmp")) return;
  static const char *way[] = {"empty_mntns: clone3", "empty_mntns: unshare"};
  for (int k = 0; k < 2; k++) {
    at = way[k];
    long p = c3(k ? 0 : EMPTY_MNTNS, SIGCHLD);
    if (!p) {
      if (k && unshare(UNSHARE_EMPTY)) _exit(100 + errno % 100);
      char cwd[100] = "";
      struct stat a, b;
      getcwd(cwd, sizeof cwd);
      // 根のマウントだけ (中身は test/nullfs.c)
      int r = strcmp(cwd, "/") != 0;
      if (stat("/", &a) || stat(".", &b) || a.st_ino != b.st_ino) r |= 2;
      if (access("/proc", F_OK) == 0 || access("/tmp", F_OK) == 0) r |= 4;
      struct { uint32_t size, fd; uint64_t id, param, ns; } q = {32, 0, ~0ull, 0, 0};
      uint64_t ids[8];
      if (syscall(458, &q, ids, 8, 0) != 1) r |= 8;
      _exit(r);
    }
    T("exit 0", "%s", how(p));
  }
  at = "empty_mntns: outside stays";
  char cwd[100] = "";
  getcwd(cwd, sizeof cwd);
  T("/tmp 1", "%s %d", cwd, mounts() > 2);
  at = "empty_mntns: in a chroot without CAP_SYS_CHROOT";
  long p = c3(0, SIGCHLD);
  if (!p) {
    if (chroot("/tmp") || chdir("/")) _exit(50);
    struct { uint32_t v; int pid; } h = {0x20080522, 0};
    struct { uint32_t e, p, i; } d[2] = {{~0u, ~0u, 0}, {~0u, ~0u, 0}};
    syscall(SYS_capget, &h, d);
    d[0].e &= ~(1u << 18);
    syscall(SYS_capset, &h, d);
    if (!unshare(UNSHARE_EMPTY)) _exit(1);
    _exit(errno == EPERM ? 0 : 2);
  }
  T("exit 0", "%s", how(p));
}

int main(void) {
  signal(SIGALRM, SIG_DFL);
  alarm(60);
  refuse("an unknown flag", 1ULL << 40, SIGCHLD);
  refuse("bits 0-7", SIGCHLD, 0);
  refuse("detached", 0x00400000, SIGCHLD);
  refuse("sighand and clear_sighand", CLONE_VM | CLONE_SIGHAND | CLEAR_SIGHAND, SIGCHLD);
  refuse("sighand without vm", CLONE_SIGHAND, SIGCHLD);
  refuse("thread without sighand", CLONE_THREAD | CLONE_VM, 0);
  refuse("thread with a signal", CLONE_THREAD | CLONE_VM | CLONE_SIGHAND, SIGCHLD);
  refuse("parent with a signal", CLONE_PARENT, SIGCHLD);
  refuse("fs and a new mount namespace", CLONE_FS | CLONE_NEWNS, SIGCHLD);
  refuse("fs and an empty one", CLONE_FS | EMPTY_MNTNS, SIGCHLD);
  refuse("autoreap with a signal", AUTOREAP, SIGCHLD);
  refuse("autoreap and parent", AUTOREAP | CLONE_PARENT, 0);
  refuse("autoreap and thread", AUTOREAP | CLONE_THREAD | CLONE_VM | CLONE_SIGHAND, 0);
  refuse("nnp and thread", NNP | CLONE_THREAD | CLONE_VM | CLONE_SIGHAND, 0);
  refuse("autokill without a pidfd", AUTOKILL | AUTOREAP | NNP, 0);
  refuse("autokill without autoreap", AUTOKILL | NNP | CLONE_PIDFD, 0);
  refuse("a big signal", 0, 65);
  reap();
  nnp();
  autokill();
  sighand();
  empty();
  printf("clone3flags: %d failed\n", bad);
  return !!bad;
}
