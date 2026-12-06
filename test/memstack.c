// cgroup v2 の memory controller の、カーネルのスタックの charge (Linux の kernel/fork.c の memcg_charge_kernel_stack と
// account_kernel_stack) が Linux と同じか。スタックは 16 KiB (arm64 の THREAD_SIZE) で、作った (親の) タスクの入れものに
// 数える (新しいタスクが入る入れものでなく):
//   thread    外で作って中に入った子は数えない。中のプロセスがスレッドを 8 つ作ると memory.stat の kernel_stack が 8 つぶん
//             増え、kernel もそれより少なくなく、memory.current も増える。スレッドが終わると戻る
//   fork      中のプロセスの子も。その子が終わると戻る
//   move      中で作った子を外へ移しても、スタックは作ったときの入れもののまま。終わると戻る
//   clone3    中のプロセスが CLONE_INTO_CGROUP で外 (根) に作った子のスタックは中に。外のプロセスが中に作った子は外に
// Linux は 1 つぶん (16 KiB) の増え減りを memory.stat に 2 秒ごとにしか出さないので、思った数になるまで 5 秒まで待つ。
// root で動かす (test/ldiff.sh --root memstack)。終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CLONE_INTO_CGROUP 0x200000000ULL
struct clone_args {
  uint64_t flags, pidfd, child_tid, parent_tid, exit_signal, stack, stack_size, tls, set_tid, set_tid_size, cgroup;
};

static const char *M = "/tmp/cgk";
static int bad;

static const char *en(int e) {
  switch (e) {
  case 0: return "ok";
  case EPERM: return "EPERM";
  case ENOENT: return "ENOENT";
  case EBUSY: return "EBUSY";
  case EINVAL: return "EINVAL";
  default: {
    static char b[32];
    snprintf(b, sizeof b, "errno %d", e);
    return b;
  }
  }
}

static char *path(const char *rel) {
  static char b[4][256];
  static int k;
  k = (k + 1) % 4;
  snprintf(b[k], sizeof b[k], "%s%s%s", M, *rel ? "/" : "", rel);
  return b[k];
}

static const char *rd(const char *p) {
  static char b[4][8192];
  static int k;
  k = (k + 1) % 4;
  int fd = open(p, O_RDONLY);
  if (fd < 0) {
    snprintf(b[k], sizeof b[k], "<%s>", en(errno));
    return b[k];
  }
  ssize_t n = read(fd, b[k], sizeof b[k] - 1);
  close(fd);
  b[k][n < 0 ? 0 : n] = 0;
  return b[k];
}

// key の値 (なければ -1)
static long long val(const char *rel, const char *key) {
  const char *s = rd(path(rel));
  size_t n = strlen(key);
  for (const char *l = s; *l;) {
    if (!strncmp(l, key, n) && l[n] == ' ')
      return atoll(l + n + 1);
    const char *nl = strchr(l, '\n');
    if (!nl)
      break;
    l = nl + 1;
  }
  return -1;
}

static long long num(const char *rel) { return atoll(rd(path(rel))); }

static const char *wr_at(const char *p, const char *s) {
  int fd = open(p, O_WRONLY);
  if (fd < 0)
    return en(errno);
  ssize_t n = write(fd, s, strlen(s));
  int e = errno;
  close(fd);
  return n < 0 ? en(e) : "ok";
}

static void wr(const char *rel, const char *s) {
  char w[160];
  snprintf(w, sizeof w, "write %s '%s'", rel, s);
  printf("%-44s %s\n", w, wr_at(path(rel), s));
}

static const long long KiB = 1024;

// m/memory.stat の kernel_stack を、want になるまで (Linux は小さな増え減りを 2 秒ごとにまとめて出す) 5 秒まで待って出す
static long long stack_is(const char *what, long long want) {
  long long v = -1;
  for (int i = 0; i < 250; i++) {
    v = val("m/memory.stat", "kernel_stack");
    if (v == want)
      break;
    usleep(20000);
  }
  printf("%-44s %lld KiB\n", what, v / KiB);
  if (v != want)
    bad++;
  return v;
}

static void range(const char *what, long long v, long long lo, long long hi) {
  int ok = v >= lo && v <= hi;
  printf("%-44s %s\n", what, v < lo ? "low" : v > hi ? "high" : "in range");
  if (!ok)
    bad++;
}

// ---- 中の子 (命令はパイプで: 't' でスレッドを 8 つ、'j' でそれを終わらせる、'f' で子を作る、'c' で根に clone3 で子を
// 作る、'k' でその子を終わらせる、'q' で終わる。答えは 'k' と、子を作ったときはその pid) ----

static int gate[2];

static void *blocked(void *a) {
  char c;
  (void)a;
  if (read(gate[0], &c, 1) < 0)
    return 0;
  return 0;
}

static void kid_loop(int cmd, int ack) {
  pthread_t th[8];
  pid_t g = -1;
  int gp[2] = {-1, -1};
  for (;;) {
    char c;
    if (read(cmd, &c, 1) != 1)
      _exit(0);
    if (c == 't') {
      if (pipe(gate) < 0)
        _exit(2);
      for (int i = 0; i < 8; i++)
        if (pthread_create(&th[i], 0, blocked, 0))
          _exit(3);
    } else if (c == 'j') {
      close(gate[1]);
      for (int i = 0; i < 8; i++)
        pthread_join(th[i], 0);
      close(gate[0]);
    } else if (c == 'f' || c == 'c') {
      if (pipe(gp) < 0)
        _exit(2);
      if (c == 'f') {
        g = fork();
      } else {
        int rd = open(M, O_RDONLY | O_DIRECTORY);
        struct clone_args ca = {.flags = CLONE_INTO_CGROUP, .exit_signal = SIGCHLD, .cgroup = (uint64_t)rd};
        g = syscall(SYS_clone3, &ca, sizeof ca);
        if (g != 0)
          close(rd);
      }
      if (g == 0) {
        close(gp[1]);
        char x;
        if (read(gp[0], &x, 1) < 0)
          _exit(1);
        _exit(0);
      }
      close(gp[0]);
      if (g < 0)
        _exit(5);
    } else if (c == 'k') {
      close(gp[1]);
      waitpid(g, 0, 0);
    } else if (c == 'q') {
      _exit(0);
    }
    char a = 'k';
    if (write(ack, &a, 1) != 1)
      _exit(4);
    if ((c == 'f' || c == 'c') && write(ack, &g, sizeof g) != sizeof g)
      _exit(4);
  }
}

struct kid {
  pid_t pid;
  int cmd, ack;
};

// m に入った子
static struct kid spawn(void) {
  int c[2], a[2];
  if (pipe(c) < 0 || pipe(a) < 0)
    exit(1);
  fflush(stdout);
  pid_t p = fork();
  if (p == 0) {
    close(c[1]);
    close(a[0]);
    if (strcmp(wr_at(path("m/cgroup.procs"), "0"), "ok"))
      _exit(9);
    char k = 'k';
    if (write(a[1], &k, 1) != 1)
      _exit(3);
    kid_loop(c[0], a[1]);
  }
  close(c[0]);
  close(a[1]);
  struct kid k = {p, c[1], a[0]};
  char x;
  if (read(k.ack, &x, 1) != 1)
    printf("%-44s %s\n", "spawn", "the child did not start");
  return k;
}

static pid_t grandchild;

static const char *ask(struct kid *k, char c) {
  char x;
  if (write(k->cmd, &c, 1) != 1 || read(k->ack, &x, 1) != 1)
    return "no answer";
  if ((c == 'f' || c == 'c') && read(k->ack, &grandchild, sizeof grandchild) != sizeof grandchild)
    return "no pid";
  return "ok";
}

// pid が rel/cgroup.procs にいるか
static const char *has(const char *rel, pid_t pid) {
  char b[32];
  snprintf(b, sizeof b, "%d\n", pid);
  const char *s = rd(path(rel));
  for (const char *l = s; *l;) {
    if (!strncmp(l, b, strlen(b)))
      return "yes";
    const char *nl = strchr(l, '\n');
    if (!nl)
      break;
    l = nl + 1;
  }
  return "no";
}

static void finish(struct kid *k) {
  close(k->cmd);
  close(k->ack);
  int st = 0;
  waitpid(k->pid, &st, 0);
  printf("%-44s %s\n", "child", WIFEXITED(st) && WEXITSTATUS(st) == 0 ? "exit 0" : "died");
}

static void sec_thread(void) {
  puts("== thread");
  stack_is("kernel_stack (empty)", 0);
  struct kid k = spawn();
  stack_is("kernel_stack (child made outside)", 0);
  long long c0 = num("m/memory.current");
  printf("%-44s %s\n", "make 8 threads", ask(&k, 't'));
  stack_is("kernel_stack (8 threads)", 8 * 16 * KiB);
  range("memory.stat kernel - kernel_stack", val("m/memory.stat", "kernel") - val("m/memory.stat", "kernel_stack"), 0, 1LL << 30);
  range("memory.current grew by", num("m/memory.current") - c0, 8 * 16 * KiB, 2048 * KiB);
  printf("%-44s %s\n", "end the threads", ask(&k, 'j'));
  stack_is("kernel_stack (threads gone)", 0);
  finish(&k);
}

static void sec_fork(void) {
  puts("== fork");
  struct kid k = spawn();
  printf("%-44s %s\n", "fork a child", ask(&k, 'f'));
  stack_is("kernel_stack (made inside)", 16 * KiB);
  printf("%-44s %s\n", "end the child", ask(&k, 'k'));
  stack_is("kernel_stack (child gone)", 0);
  finish(&k);
}

static void sec_move(void) {
  puts("== move");
  struct kid k = spawn();
  printf("%-44s %s\n", "fork a child", ask(&k, 'f'));
  stack_is("kernel_stack", 16 * KiB);
  char b[32];
  snprintf(b, sizeof b, "%d", grandchild);
  printf("%-44s %s\n", "move the child out", wr_at(path("cgroup.procs"), b));
  printf("%-44s %s\n", "m/cgroup.procs has it", has("m/cgroup.procs", grandchild));
  stack_is("kernel_stack (moved out)", 16 * KiB);
  printf("%-44s %s\n", "end the child", ask(&k, 'k'));
  stack_is("kernel_stack (child gone)", 0);
  finish(&k);
}

static void sec_clone3(void) {
  puts("== clone3");
  struct kid k = spawn();
  printf("%-44s %s\n", "clone3 from inside into the root", ask(&k, 'c'));
  printf("%-44s %s\n", "cgroup.procs has it", has("cgroup.procs", grandchild));
  stack_is("kernel_stack (made inside, lives outside)", 16 * KiB);
  printf("%-44s %s\n", "end the child", ask(&k, 'k'));
  stack_is("kernel_stack (child gone)", 0);
  finish(&k);
  int pd = open(path("m"), O_RDONLY | O_DIRECTORY);
  int gp[2];
  if (pd < 0 || pipe(gp) < 0)
    exit(1);
  struct clone_args ca = {.flags = CLONE_INTO_CGROUP, .exit_signal = SIGCHLD, .cgroup = (uint64_t)pd};
  fflush(stdout);
  long c = syscall(SYS_clone3, &ca, sizeof ca);
  if (c == 0) {
    close(gp[1]);
    char x;
    if (read(gp[0], &x, 1) < 0)
      _exit(1);
    _exit(0);
  }
  close(gp[0]);
  printf("%-44s %s\n", "clone3 from outside into m", c < 0 ? en(errno) : "ok");
  printf("%-44s %s\n", "m/cgroup.procs has it", has("m/cgroup.procs", c));
  stack_is("kernel_stack (made outside, lives inside)", 0);
  close(gp[1]);
  waitpid(c, 0, 0);
  close(pd);
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  if (geteuid() != 0) {
    printf("memstack: needs root\n");
    return 1;
  }
  mkdir(M, 0755);
  if (mount("cgroup2", M, "cgroup2", 0, NULL) < 0) {
    printf("mount cgroup2: %s\n", en(errno));
    return 1;
  }
  wr("cgroup.subtree_control", "+memory");
  printf("%-44s %s\n", "mkdir m", mkdir(path("m"), 0755) < 0 ? en(errno) : "ok");
  sec_thread();
  sec_fork();
  sec_move();
  sec_clone3();
  usleep(100000);
  printf("%-44s %s\n", "rmdir m", rmdir(path("m")) < 0 ? en(errno) : "ok");
  // 根の +memory を戻す (同じ VM で次に動くテストのために。出さない)
  wr_at(path("cgroup.subtree_control"), "-memory");
  umount(M);
  rmdir(M);
  printf("memstack: %d bad\n", bad);
  return bad;
}
