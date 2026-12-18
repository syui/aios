// cgroup v2 の freezer で「凍った」と数えるもの (Linux の cgroup_enter_frozen): 凍らせるわなで眠るものと、グループの
// 止まり (do_signal_stop)、ptrace の止まり (ptrace_stop)、vfork の子を待つ親 (wait_for_vfork_done)。cgroup.events の
// frozen は、凍らせていて、中と子孫がみなそうなら 1 (Linux の cgroup_frozen_state)。消すときは rmdir の答えも出す
//   stop     SIGSTOP で止めたプロセスのいる cgroup を凍らせる: frozen 1、State は T。凍ったまま SIGCONT しても凍ったまま
//            (State は S)、とかすと走る
//   ptrace   PTRACE_SEIZE と PTRACE_INTERRUPT で止めたもの (State は t) のいる cgroup: frozen 1
//   vfork    vfork の子 (同じ cgroup で眠る) を待つ親のいる cgroup: frozen 1。親は眠ったまま (走った時間がのびない)
//   nonleaf  中にプロセスのいる親と空の子 (7.4-rc7 の直し): 親を凍らせても、中のプロセスが凍るまで親は frozen 0
//            (7.4-rc6 までは、空の子が凍ると親も 1 になった)。中のプロセスは、凍れない眠り (seccomp の
//            WAIT_KILLABLE_RECV で listener が受けとった getppid。凍らせると State は S から D に) にいて、答えを返すと凍る
// root で動かす (test/ldiff.sh --root cgfreeze)。pid は出さない。終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static const char *M = "/tmp/cgf";
static int bad;

static char *path(const char *rel) {
  static char b[4][256];
  static int k;
  char *p = b[k++ & 3];
  snprintf(p, 256, "%s/%s", M, rel);
  return p;
}

static void wr(const char *rel, const char *v) {
  int fd = open(path(rel), O_WRONLY);
  if (fd < 0 || write(fd, v, strlen(v)) < 0) {
    printf("%-40s <%s>\n", rel, strerror(errno));
    bad++;
  }
  if (fd >= 0)
    close(fd);
}

// 消す (中のものがみな終わっていれば、すぐ消せる)
static void rm(const char *rel) {
  int r = rmdir(path(rel));
  printf("%-40s %s\n", rel, r ? strerror(errno) : "removed");
  if (r)
    bad++;
}

static void wrn(const char *rel, int n) {
  char b[32];
  snprintf(b, sizeof b, "%d", n);
  wr(rel, b);
}

// cgroup.events の frozen の値 (読めなければ -1)
static int frozen(const char *rel) {
  char b[256];
  int fd = open(path(rel), O_RDONLY);
  if (fd < 0)
    return -1;
  ssize_t n = read(fd, b, sizeof b - 1);
  close(fd);
  if (n <= 0)
    return -1;
  b[n] = 0;
  char *f = strstr(b, "frozen ");
  return f ? f[7] - '0' : -1;
}

// frozen が want になるまで (2 秒まで) 待って出す
static void wait_frozen(const char *what, const char *rel, int want) {
  int v = -1;
  for (int i = 0; i < 200 && (v = frozen(rel)) != want; i++)
    usleep(10000);
  printf("%-40s frozen %d\n", what, v);
  if (v != want)
    bad++;
}

// /proc/PID/status の State の 1 文字
static char state(pid_t p) {
  char f[64], l[256];
  snprintf(f, sizeof f, "/proc/%d/status", p);
  FILE *fp = fopen(f, "r");
  char s = '?';
  while (fp && fgets(l, sizeof l, fp))
    if (!strncmp(l, "State:", 6))
      s = l[7];
  if (fp)
    fclose(fp);
  return s;
}

// State が want になるまで (1 秒まで) 待って出す
static void wait_state(const char *what, pid_t p, char want) {
  char s = '?';
  for (int i = 0; i < 100 && (s = state(p)) != want; i++)
    usleep(10000);
  printf("%-40s %c\n", what, s);
  if (s != want)
    bad++;
}

// /proc/PID/stat の utime + stime (tick)
static long cputime(pid_t p) {
  char f[64], b[1024];
  snprintf(f, sizeof f, "/proc/%d/stat", p);
  int fd = open(f, O_RDONLY);
  if (fd < 0)
    return -1;
  ssize_t n = read(fd, b, sizeof b - 1);
  close(fd);
  if (n <= 0)
    return -1;
  b[n] = 0;
  char *s = strrchr(b, ')');
  long ut = 0, st = 0;
  if (!s || sscanf(s + 2, "%*c %*d %*d %*d %*d %*d %*u %*u %*u %*u %*u %ld %ld", &ut, &st) != 2)
    return -1;
  return ut + st;
}

static pid_t sleeper(void) {
  pid_t p = fork();
  if (p == 0) {
    for (;;)
      pause();
  }
  return p;
}

static void reap(const char *what, pid_t p) {
  int st, r = 0;
  for (int i = 0; i < 200 && (r = waitpid(p, &st, WNOHANG)) == 0; i++)
    usleep(10000);
  if (r == 0) {
    kill(p, SIGKILL);
    waitpid(p, &st, 0);
    bad++;
    printf("%-40s timeout\n", what);
  } else if (r < 0)
    printf("%-40s <%s>\n", what, strerror(errno));
  else if (WIFSIGNALED(st))
    printf("%-40s signal %d\n", what, WTERMSIG(st));
  else
    printf("%-40s exit %d\n", what, WEXITSTATUS(st));
}

static void sec_stop(void) {
  puts("== stop");
  mkdir(path("s"), 0755);
  pid_t p = sleeper();
  wrn("s/cgroup.procs", p);
  kill(p, SIGSTOP);
  wait_state("stopped State", p, 'T');
  wr("s/cgroup.freeze", "1");
  wait_frozen("freeze with a stopped task", "s/cgroup.events", 1);
  wait_state("stopped and frozen State", p, 'T');
  // 凍ったまま続けさせても、凍ったまま
  kill(p, SIGCONT);
  usleep(100000);
  wait_frozen("SIGCONT while frozen", "s/cgroup.events", 1);
  wait_state("continued but frozen State", p, 'S');
  wr("s/cgroup.freeze", "0");
  wait_frozen("thaw", "s/cgroup.events", 0);
  kill(p, SIGTERM);
  reap("stopped task after thaw and SIGTERM", p);
  rm("s");
}

static void sec_ptrace(void) {
  puts("== ptrace");
  mkdir(path("t"), 0755);
  pid_t p = sleeper();
  wrn("t/cgroup.procs", p);
  printf("%-40s %s\n", "PTRACE_SEIZE", ptrace(PTRACE_SEIZE, p, 0, 0) ? strerror(errno) : "ok");
  printf("%-40s %s\n", "PTRACE_INTERRUPT", ptrace(PTRACE_INTERRUPT, p, 0, 0) ? strerror(errno) : "ok");
  int st;
  waitpid(p, &st, __WALL);
  printf("%-40s %s\n", "tracee stopped", WIFSTOPPED(st) ? "yes" : "no");
  wait_state("traced State", p, 't');
  wr("t/cgroup.freeze", "1");
  wait_frozen("freeze with a traced task", "t/cgroup.events", 1);
  wr("t/cgroup.freeze", "0");
  wait_frozen("thaw", "t/cgroup.events", 0);
  ptrace(PTRACE_DETACH, p, 0, 0);
  kill(p, SIGKILL);
  reap("traced task after SIGKILL", p);
  rm("t");
}

static void sec_vfork(void) {
  puts("== vfork");
  mkdir(path("v"), 0755);
  int go[2];
  if (pipe(go))
    return;
  pid_t v = fork();
  if (v == 0) {
    // cgroup に入ってから vfork する。vfork の子は、とかされて SIGKILL されるまで眠る。親はそれを待つ
    char c;
    close(go[1]);
    if (read(go[0], &c, 1) != 1)
      _exit(1);
    if (vfork() == 0) {
      for (;;)
        syscall(SYS_ppoll, 0, 0, 0, 0, 8);
    }
    _exit(0);
  }
  close(go[0]);
  wrn("v/cgroup.procs", v);
  if (write(go[1], "x", 1) != 1)
    bad++;
  close(go[1]);
  // 親が vfork の子を待ちはじめるまで (子が cgroup.procs に出るまで)
  for (int i = 0; i < 100; i++) {
    int fd = open(path("v/cgroup.procs"), O_RDONLY);
    char b[256];
    ssize_t n = fd < 0 ? -1 : read(fd, b, sizeof b - 1);
    if (fd >= 0)
      close(fd);
    if (n > 0 && memchr(b, '\n', n) != b + n - 1)
      break;
    usleep(10000);
  }
  usleep(50000);
  wait_state("vfork parent State", v, 'D');
  wr("v/cgroup.freeze", "1");
  wait_frozen("freeze with a vfork parent", "v/cgroup.events", 1);
  // 凍っているあいだ、親は走らない
  long t0 = cputime(v);
  usleep(500000);
  long t1 = cputime(v);
  printf("%-40s %s\n", "vfork parent CPU time while frozen", t1 - t0 <= 2 ? "still" : "grows");
  if (t1 - t0 > 2)
    bad++;
  wr("v/cgroup.freeze", "0");
  wait_frozen("thaw", "v/cgroup.events", 0);
  wr("v/cgroup.kill", "1");
  reap("vfork parent after cgroup.kill", v);
  rm("v");
}

// 凍れない眠り: seccomp の WAIT_KILLABLE_RECV のフィルタが止めた getppid (listener が受けとったあとは SIGKILL でだけ
// 起きる。Linux の seccomp_do_user_notification の wait_for_completion_killable、State は D)。凍ったとは数えない
static long install_notif(void) {
  struct sock_filter f[] = {
      BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_getppid, 0, 1),
      BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_USER_NOTIF),
      BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
  };
  struct sock_fprog prog = {4, f};
  return syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_NEW_LISTENER | SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV, &prog);
}

static void send_fd(int s, int fd) {
  char c[CMSG_SPACE(sizeof(int))];
  struct iovec iov = {"L", 1};
  struct msghdr m = {0};
  m.msg_iov = &iov;
  m.msg_iovlen = 1;
  m.msg_control = c;
  m.msg_controllen = sizeof c;
  struct cmsghdr *cm = CMSG_FIRSTHDR(&m);
  cm->cmsg_level = SOL_SOCKET;
  cm->cmsg_type = SCM_RIGHTS;
  cm->cmsg_len = CMSG_LEN(sizeof(int));
  memcpy(CMSG_DATA(cm), &fd, sizeof fd);
  if (sendmsg(s, &m, 0) < 0)
    _exit(90);
}

static int recv_fd(int s) {
  char c[CMSG_SPACE(sizeof(int))], b;
  struct iovec iov = {&b, 1};
  struct msghdr m = {0};
  m.msg_iov = &iov;
  m.msg_iovlen = 1;
  m.msg_control = c;
  m.msg_controllen = sizeof c;
  if (recvmsg(s, &m, 0) != 1)
    return -1;
  struct cmsghdr *cm = CMSG_FIRSTHDR(&m);
  int fd = -1;
  if (cm && cm->cmsg_type == SCM_RIGHTS)
    memcpy(&fd, CMSG_DATA(cm), sizeof fd);
  return fd;
}

static void sec_nonleaf(void) {
  puts("== nonleaf");
  mkdir(path("n"), 0755);
  mkdir(path("n/c"), 0755);
  int sv[2];
  if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv))
    return;
  pid_t p = fork();
  if (p == 0) {
    // cgroup に入ってから、フィルタをかけて listener を親にわたし、getppid で答えを待つ
    char c;
    close(sv[0]);
    if (read(sv[1], &c, 1) != 1 || prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0))
      _exit(80);
    long l = install_notif();
    if (l < 0)
      _exit(81);
    send_fd(sv[1], l);
    close(l);
    syscall(SYS_getppid);
    for (;;)
      pause();
  }
  close(sv[1]);
  wrn("n/cgroup.procs", p);
  if (write(sv[0], "x", 1) != 1)
    bad++;
  int l = recv_fd(sv[0]);
  struct seccomp_notif n;
  memset(&n, 0, sizeof n);
  printf("%-40s %s\n", "NOTIF_RECV", l >= 0 && ioctl(l, SECCOMP_IOCTL_NOTIF_RECV, &n) == 0 ? "ok" : strerror(errno));
  // 受けとられたあとも、起こされるまではふつうの眠り (S)。凍らせる知らせで起きると SIGKILL でだけ起きる眠り (D) に移る
  // (Linux の seccomp_do_user_notification の should_sleep_killable)
  wait_state("waiting for the listener State", p, 'S');
  wr("n/cgroup.freeze", "1");
  int child = frozen("n/c/cgroup.events"), parent = frozen("n/cgroup.events");
  printf("%-40s frozen %d\n", "empty child right after freeze", child);
  printf("%-40s frozen %d\n", "parent right after freeze", parent);
  usleep(300000);
  printf("%-40s frozen %d\n", "parent while its task cannot freeze", frozen("n/cgroup.events"));
  wait_state("task that cannot freeze State", p, 'D');
  // 答えると、getppid から戻って凍る
  struct seccomp_notif_resp r = {.id = n.id};
  printf("%-40s %s\n", "NOTIF_SEND", ioctl(l, SECCOMP_IOCTL_NOTIF_SEND, &r) == 0 ? "ok" : strerror(errno));
  wait_frozen("parent once its task froze", "n/cgroup.events", 1);
  wr("n/cgroup.freeze", "0");
  wait_frozen("thaw", "n/cgroup.events", 0);
  kill(p, SIGKILL);
  reap("notified task after SIGKILL", p);
  close(l);
  close(sv[0]);
  rm("n/c");
  rm("n");
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  if (getuid() != 0) {
    puts("run as root (test/ldiff.sh --root cgfreeze)");
    return 2;
  }
  mkdir(M, 0755);
  if (mount("cgroup2", M, "cgroup2", 0, 0)) {
    printf("mount cgroup2: %s\n", strerror(errno));
    return 2;
  }
  sec_stop();
  sec_ptrace();
  sec_vfork();
  sec_nonleaf();
  umount(M);
  rmdir(M);
  return bad;
}
