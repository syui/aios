// PID の namespace の 1 番 (init) と入れ子 (Linux の kernel/pid_namespace.c、kernel/signal.c の SIGNAL_UNKILLABLE、
// kernel/exit.c の find_child_reaper): 受けると言っていないシグナルは中からも外からも効かない (外からの KILL と STOP は効く)、
// みなし子は中の 1 番 (か中の subreaper) がひきとる、1 番が終わると中のみながいなくなってから wait が返り、もう中には作れない
// (ENOMEM)、入れ子の番号 (どの段からもその段の番号で見える)、setns、clone の断りかた、中の reboot。
// 引数に名前をあげれば、その組だけ。ひとつずつ、別の子で動かす
// test/ldiff.sh pidnslife で Linux とくらべる。CI (vm-ctests) では、下の want とちがえば 1
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/sched.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/reboot.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int bad;
static const char *e(long r) { return r < 0 ? strerrorname_np(errno) : "0"; }

// 出したものが want とちがえば bad
#define T(want, ...) do { \
    char got_[256]; \
    snprintf(got_, sizeof got_, __VA_ARGS__); \
    printf("%s%s\n", got_, strcmp(got_, want) ? "   <- want " want : ""); \
    if (strcmp(got_, want)) bad = 1; \
  } while (0)

static const char *how(int st) {
  static char b[40];
  if (WIFEXITED(st)) snprintf(b, sizeof b, "exit %d", WEXITSTATUS(st));
  else if (WIFSIGNALED(st)) snprintf(b, sizeof b, "signal %d", WTERMSIG(st));
  else if (WIFSTOPPED(st)) snprintf(b, sizeof b, "stop %d", WSTOPSIG(st));
  else snprintf(b, sizeof b, "cont");
  return b;
}

static void nap(int ms) { usleep(ms * 1000); }

static int map(const char *f, const char *s) {
  int fd = open(f, O_WRONLY);
  int r = fd < 0 ? -1 : write(fd, s, strlen(s));
  if (fd >= 0) close(fd);
  return r;
}

// ユーザーと PID の namespace を新しくする (次の子が 1 番)。root でなくてよい
static void enter(void) {
  char m[40];
  int u = getuid(), g = getgid();
  if (unshare(CLONE_NEWUSER | CLONE_NEWPID | CLONE_NEWNS)) { printf("unshare: %s\n", e(-1)); exit(3); }
  map("/proc/self/setgroups", "deny");
  snprintf(m, sizeof m, "0 %d 1", u);
  map("/proc/self/uid_map", m);
  snprintf(m, sizeof m, "0 %d 1", g);
  map("/proc/self/gid_map", m);
}

// f を新しい namespace の 1 番で動かし、終わりかた
static int as_init(int (*f)(void)) {
  int st = 0;
  pid_t p = fork();
  if (!p) _exit(f() | bad);
  while (waitpid(p, &st, 0) < 0 && errno == EINTR);
  return st;
}

static void nothing(int s) { (void)s; }
static volatile int got;
static void note(int s) { got = s; }
static void on(int s, void (*f)(int)) {
  struct sigaction a = { .sa_handler = f };
  sigaction(s, &a, 0);
}

// ---- 1 番へのシグナル ----

static int sig_in(void) {
  T("1 0", "%d %d", getpid(), getppid());
  static const int all[] = { SIGTERM, SIGHUP, SIGINT, SIGQUIT, SIGUSR1, SIGALRM, SIGPIPE, SIGTSTP, SIGSEGV, 40, SIGKILL, SIGSTOP };
  int n = 0;
  for (unsigned i = 0; i < sizeof all / sizeof *all; i++) n += kill(1, all[i]) == 0;
  T("from itself: sent 12, alive", "from itself: sent %d, alive", n);
  pid_t c = fork();
  if (!c) {
    int k = 0;
    for (unsigned i = 0; i < sizeof all / sizeof *all; i++) k += kill(1, all[i]) == 0 && !syscall(SYS_tgkill, 1, 1, all[i]);
    _exit(k);
  }
  int st;
  waitpid(c, &st, 0);
  T("from a child: exit 12", "from a child: %s", how(st));
  // 待っているあいだに来ても、待ちは切れない
  c = fork();
  if (!c) { nap(60); kill(1, SIGTERM); kill(1, SIGUSR1); _exit(0); }
  struct timespec ts = { 0, 200000000 }, left = { 0, 0 };
  int r = nanosleep(&ts, &left);
  T("sleep: 0", "sleep: %s", e(r));
  waitpid(c, &st, 0);
  // タイマーと、読む人のいない pipe
  struct itimerval it = { { 0, 0 }, { 0, 30000 } };
  setitimer(ITIMER_REAL, &it, 0);
  nap(80);
  int p[2];
  if (pipe(p)) return 1;
  close(p[0]);
  r = write(p[1], "x", 1);
  T("alarm and SIGPIPE: EPIPE", "alarm and SIGPIPE: %s", e(r));
  // ハンドラがあれば来る
  on(SIGTERM, note);
  kill(1, SIGTERM);
  T("handler: 15", "handler: %d", got);
  // ブロックしているあいだはたまる。外したときに SIG_DFL なら何も起きず、sigwait なら受けとれる
  sigset_t s, pend;
  sigemptyset(&s);
  sigaddset(&s, SIGUSR2);
  sigprocmask(SIG_BLOCK, &s, 0);
  kill(1, SIGUSR2);
  sigpending(&pend);
  int was = sigismember(&pend, SIGUSR2), num = 0;
  sigwait(&s, &num);
  kill(1, SIGUSR2);
  sigprocmask(SIG_UNBLOCK, &s, 0);
  T("blocked: pending 1, sigwait 12, then alive", "blocked: pending %d, sigwait %d, then alive", was, num);
  // kill(-1): 1 番と自分のほか
  int q[2];
  if (pipe(q)) return 1;
  for (int i = 0; i < 3; i++)
    if (!fork()) { close(q[0]); if (write(q[1], "r", 1)) {} pause(); _exit(0); }
  close(q[1]);
  char b[3];
  for (int i = 0; i < 3; i++) if (read(q[0], b, 1)) {}
  r = kill(-1, SIGKILL);
  int killed = 0;
  while (wait(&st) > 0) killed += WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL;
  T("kill(-1): 0, 3 killed", "kill(-1): %s, %d killed", e(r), killed);
  r = kill(-1, SIGTERM);
  T("kill(-1) alone: ESRCH", "kill(-1) alone: %s", e(r));
  // CLONE_PARENT (兄弟) は作れない
  long l = syscall(SYS_clone, CLONE_PARENT | SIGCHLD, 0, 0, 0, 0);
  if (!l) _exit(0);
  T("CLONE_PARENT: EINVAL", "CLONE_PARENT: %s", e(l));
  return 5;
}

static int bad_access(void) { *(volatile int *)8 = 1; return 0; }
static int trap_ignored(void) { on(SIGSEGV, SIG_IGN); *(volatile int *)8 = 1; return 0; }
static int just_exit(void) { return 9; }

static void t_signals(void) {
  enter();
  T("init: exit 5", "init: %s", how(as_init(sig_in)));
}

static void t_fault(void) {
  enter();
  T("a fault kills init: signal 11", "a fault kills init: %s", how(as_init(bad_access)));
}

static void t_fault2(void) {
  enter();
  T("an ignored fault too: signal 11", "an ignored fault too: %s", how(as_init(trap_ignored)));
}

// 外から: KILL と STOP だけが効く
static void t_outside(void) {
  enter();
  pid_t p = fork();
  if (!p) { on(SIGUSR2, note); while (got != SIGUSR2) nap(10); on(SIGUSR2, SIG_DFL); for (;;) pause(); }
  nap(50);
  int st = 0;
  for (int s = 1; s < 32; s++) if (s != SIGKILL && s != SIGSTOP && s != SIGUSR2 && s != SIGCONT) kill(p, s);
  nap(50);
  T("others from outside: 0", "others from outside: %d", waitpid(p, &st, WNOHANG | WUNTRACED));
  kill(p, SIGTSTP);
  nap(30);
  T("SIGTSTP: 0", "SIGTSTP: %d", waitpid(p, &st, WNOHANG | WUNTRACED));
  kill(p, SIGSTOP);
  int same = waitpid(p, &st, WUNTRACED) == p;
  T("SIGSTOP: 1 stop 19", "SIGSTOP: %d %s", same, how(st));
  kill(p, SIGCONT);
  same = waitpid(p, &st, WCONTINUED) == p;
  T("SIGCONT: 1 cont", "SIGCONT: %d %s", same, WIFCONTINUED(st) ? "cont" : "?");
  kill(p, SIGUSR2);
  nap(50);
  kill(p, SIGUSR2);
  nap(30);
  T("a handler removed: 0", "a handler removed: %d", waitpid(p, &st, WNOHANG));
  kill(p, SIGKILL);
  waitpid(p, &st, 0);
  T("SIGKILL: signal 9", "SIGKILL: %s", how(st));
}

// 外から来たものの si_pid は 0
static int si_in(void) {
  sigset_t s;
  sigemptyset(&s);
  sigaddset(&s, SIGUSR1);
  sigprocmask(SIG_BLOCK, &s, 0);
  siginfo_t si;
  memset(&si, 0, sizeof si);
  sigwaitinfo(&s, &si);
  T("from outside: si_pid 0 si_code 0", "from outside: si_pid %d si_code %d", si.si_pid, si.si_code);
  return 0;
}

static void t_sipid(void) {
  enter();
  pid_t p = fork();
  if (!p) _exit(si_in() | bad);
  nap(60);
  kill(p, SIGUSR1);
  int st;
  waitpid(p, &st, 0);
  T("exit 0", "%s", how(st));
}

// ---- みなし子 ----

static int orphan_in(void) {
  // 孫は 1 番のもの (外の subreaper でなく)
  int q[2];
  if (pipe(q)) return 1;
  pid_t c = fork();
  if (!c) {
    if (!fork()) {
      while (getppid() == 2) nap(5);
      int pp = getppid();
      if (write(q[1], &pp, sizeof pp)) {}
      _exit(7);
    }
    _exit(0);
  }
  int st, pp = -1;
  T("the child: 2 2", "the child: %d %d", c, waitpid(c, &st, 0));
  if (read(q[0], &pp, sizeof pp)) {}
  pid_t w = wait(&st);
  T("an orphan: parent 1, waited 3 exit 7", "an orphan: parent %d, waited %d %s", pp, w, how(st));
  // 中の subreaper のほうが先
  c = fork();
  if (!c) {
    prctl(PR_SET_CHILD_SUBREAPER, 1);
    if (!fork()) {
      int me = getppid();
      if (!fork()) {
        while (getppid() != me) nap(5);
        pp = getppid();
        if (write(q[1], &pp, sizeof pp)) {}
        _exit(8);
      }
      _exit(0);
    }
    int n = 0;
    while (wait(&st) > 0) n++;
    _exit(n);
  }
  if (read(q[0], &pp, sizeof pp)) {}
  waitpid(c, &st, 0);
  T("a subreaper inside: parent 4, exit 2", "a subreaper inside: parent %d, %s", pp, how(st));
  return 0;
}

static void t_orphans(void) {
  prctl(PR_SET_CHILD_SUBREAPER, 1);
  enter();
  T("exit 0", "%s", how(as_init(orphan_in)));
  int r = waitpid(-1, 0, WNOHANG);
  T("nothing for the subreaper outside: ECHILD", "nothing for the subreaper outside: %s", e(r));
}

// ---- 1 番の終わり ----

static int pfd[2];

static int leave(void) {
  for (int i = 0; i < 20; i++)
    if (!fork()) {
      for (int s = 1; s < 32; s++) on(s, SIG_IGN);
      setsid();
      if (i % 2 && fork()) _exit(0);
      for (;;) pause();
    }
  nap(100);
  return 6;
}

static void t_death(void) {
  if (pipe(pfd)) return;
  enter();
  int st = as_init(leave);
  close(pfd[1]);
  // もうだれも書く口を持っていない: 待たずに終わり (0) が読める
  fcntl(pfd[0], F_SETFL, O_NONBLOCK);
  char c;
  int r = read(pfd[0], &c, 1);
  T("init ended (exit 6): the pipe says 0", "init ended (%s): the pipe says %s", how(st), r < 0 ? e(r) : r ? "data" : "0");
  pid_t p = fork();
  if (!p) _exit(0);
  T("fork into a dead namespace: ENOMEM", "fork into a dead namespace: %s", e(p));
  r = unshare(CLONE_NEWPID);
  T("unshare again: EINVAL", "unshare again: %s", e(r));
}

static void *idle(void *a) { (void)a; for (;;) pause(); }


// 1 番のスレッドと子がいるまま exit_group、代表だけが先に終わる
static void *last(void *a) {
  (void)a;
  nap(100);
  T("the leader is gone: child 1", "the leader is gone: child %d", fork() == 0 ? (_exit(0), 0) : wait(0) > 0);
  exit(4 | bad);
}
static int threads_in(void) {
  pthread_t t;
  for (int i = 0; i < 3; i++) pthread_create(&t, 0, idle, 0);
  if (!fork()) for (;;) pause();
  nap(30);
  return 3;
}
static int leader_in(void) {
  pthread_t t;
  pthread_create(&t, 0, last, 0);
  syscall(SYS_exit, 0);
  return 0;
}

static void t_threads(void) {
  enter();
  T("with threads: exit 3", "with threads: %s", how(as_init(threads_in)));
}

static void t_leader(void) {
  enter();
  T("the leader first: exit 4", "the leader first: %s", how(as_init(leader_in)));
}

// 外の人が中へ入れた子 (setns してから fork) も、1 番といっしょに終わる
static void t_setns(void) {
  enter();
  pid_t p = fork();
  if (!p) for (;;) pause();
  char f[64];
  snprintf(f, sizeof f, "/proc/%d/ns/pid", p);
  int fd = open(f, O_RDONLY);
  int me = open("/proc/self/ns/pid", O_RDONLY);
  // いまの子の namespace をもとに戻してから入る
  int back = setns(me, CLONE_NEWPID);
  T("setns to the parent's: EPERM", "setns to the parent's: %s", e(back));
  int r = setns(fd, CLONE_NEWPID);
  T("setns: 0", "setns: %s", e(r));
  int q[2];
  if (pipe(q)) return;
  pid_t c = fork();
  if (!c) {
    int v[2] = { getpid(), getppid() };
    if (write(q[1], v, sizeof v)) {}
    // 中の人からは、1 番にも見える番号で
    for (;;) pause();
  }
  int v[2] = { -1, -1 };
  if (read(q[0], v, sizeof v)) {}
  T("injected: pid 2 ppid 0", "injected: pid %d ppid %d", v[0], v[1]);
  kill(p, SIGKILL);
  int st = 0;
  // 中の子は 1 番といっしょに KILL。片づけるのは親の自分 (Linux は、それまで 1 番の終わりを知らせない。aios は、終わるまで待つ
  // だけ: doc/linux.md)
  waitpid(c, &st, 0);
  T("the injected: signal 9", "the injected: %s", how(st));
  waitpid(p, &st, 0);
  T("init: signal 9", "init: %s", how(st));
}

// ---- 入れ子 ----

static void nspid(const char *what, const char *path) {
  char b[4096], *l;
  int fd = open(path, O_RDONLY);
  int n = fd < 0 ? 0 : read(fd, b, sizeof b - 1);
  if (fd >= 0) close(fd);
  b[n < 0 ? 0 : n] = 0;
  l = strstr(b, "NSpid:");
  if (!l) { printf("%s: none\n", what); bad = 1; return; }
  l[strcspn(l, "\n")] = 0;
  for (char *p = l; *p; p++) if (*p == '\t') *p = ' ';
  // いちばん外の番号はきまっていないので、外から見たときは数だけ
  int k = 0;
  for (char *p = l; *p; p++) k += *p == ' ';
  char *inner = strchr(l + 7, ' ');
  printf("%s: %d levels, inner%s\n", what, k, inner ? inner : " -");
}

static int in2(void) {
  T("inner: 1 0", "inner: %d %d", getpid(), getppid());
  pid_t c = fork();
  if (!c) { T("inner child: 2 1", "inner child: %d %d", getpid(), getppid()); _exit(bad); }
  int st;
  T("inner wait: 2 2", "inner wait: %d %d", c, waitpid(c, &st, 0));
  int r = kill(3, 0);
  T("no 3 here: ESRCH", "no 3 here: %s", e(r));
  if (write(pfd[1], "x", 1)) {}
  nap(150);
  return 2;
}

static int in1(void) {
  T("outer: 1 0", "outer: %d %d", getpid(), getppid());
  int r = unshare(CLONE_NEWPID);
  T("unshare: 0", "unshare: %s", e(r));
  T("still 1", "still %d", getpid());
  r = unshare(CLONE_NEWPID);
  T("twice: EINVAL", "twice: %s", e(r));
  // スレッドは作れない (子の namespace が自分のとちがう)
  long l = syscall(SYS_clone, CLONE_VM | CLONE_SIGHAND | CLONE_THREAD, 0, 0, 0, 0);
  T("a thread: EINVAL", "a thread: %s", e(l));
  pid_t p = fork();
  if (!p) _exit(in2() | bad);
  T("the inner init is 2 here", "the inner init is %d here", p);
  char c;
  if (read(pfd[0], &c, 1)) {}
  r = kill(2, 0) || kill(2, SIGTERM);
  T("kill 2: 0", "kill 2: %s", e(r));
  pid_t g = getpgid(2);
  T("its group is outside: 0", "its group is outside: %d", g);
  siginfo_t si;
  memset(&si, 0, sizeof si);
  waitid(P_ALL, 0, &si, WEXITED | WNOWAIT);
  int st;
  pid_t w = wait(&st);
  T("wait: 2 2 exit 2", "wait: %d %d %s", si.si_pid, w, how(st));
  p = fork();
  if (!p) _exit(0);
  T("fork again: ENOMEM", "fork again: %s", e(p));
  return 0;
}

static void t_nested(void) {
  if (pipe(pfd)) return;
  enter();
  T("exit 0", "%s", how(as_init(in1)));
}

static void hold2(void) { if (write(pfd[1], "x", 1)) {} for (;;) pause(); }
static int hold1(void) {
  if (unshare(CLONE_NEWPID)) return 1;
  pid_t p = fork();
  if (!p) hold2();
  for (;;) pause();
}

static void t_status(void) {
  if (pipe(pfd)) return;
  enter();
  pid_t p = fork();
  if (!p) hold1();
  char c, f[80];
  if (read(pfd[0], &c, 1)) {}
  snprintf(f, sizeof f, "/proc/%d/status", p);
  nspid("NSpid of init", f);
  snprintf(f, sizeof f, "/proc/%d/task/%d/children", p, p);
  FILE *h = fopen(f, "r");
  int kid = 0;
  if (h) { if (fscanf(h, "%d", &kid) != 1) kid = 0; fclose(h); }
  T("its child is seen: 1", "its child is seen: %d", kid > p);
  snprintf(f, sizeof f, "/proc/%d/status", kid);
  nspid("NSpid of the inner init", f);
  // 外の 1 つを殺せば、入れ子の中もいなくなる
  int fd = syscall(SYS_pidfd_open, kid, 0);
  kill(p, SIGKILL);
  int st;
  waitpid(p, &st, 0);
  struct pollfd pf = { fd, POLLIN, 0 };
  int r = poll(&pf, 1, 0);
  T("signal 9, the inner one is gone: 1", "%s, the inner one is gone: %d", how(st), r);
}

// 自分の proc をマウントすれば、中の番号だけ
static int proc_in(void) {
  int r = mount("proc", "/proc", "proc", 0, 0);
  if (r) { printf("mount proc: %s\n", e(r)); return 0; }
  char b[64];
  ssize_t n = readlink("/proc/self", b, sizeof b - 1);
  b[n < 0 ? 0 : n] = 0;
  T("/proc/self: 1", "/proc/self: %s", b);
  nspid("NSpid from inside", "/proc/self/status");
  T("/proc/2: ENOENT", "/proc/2: %s", e(access("/proc/2", F_OK)));
  return 0;
}

static void t_proc(void) {
  enter();
  T("exit 0", "%s", how(as_init(proc_in)));
}

// ---- 中の reboot ----

static int cmd;
static int reboot_in(void) {
  pid_t c = fork();
  if (!c) { int r = reboot(0x1234); T("bad cmd: EINVAL", "bad cmd: %s", e(r)); reboot(cmd); _exit(0); }
  for (;;) pause();
}

static void t_reboot(void) {
  enter();
  cmd = RB_POWER_OFF;
  T("power off: signal 2", "power off: %s", how(as_init(reboot_in)));
}

static void t_restart(void) {
  enter();
  cmd = RB_AUTOBOOT;
  T("restart: signal 1", "restart: %s", how(as_init(reboot_in)));
}

static void t_exit(void) {
  enter();
  T("exit 9", "%s", how(as_init(just_exit)));
  on(SIGCHLD, nothing);
}

static const struct { const char *name; void (*f)(void); } tests[] = {
  { "signals", t_signals }, { "fault", t_fault }, { "fault2", t_fault2 }, { "outside", t_outside }, { "sipid", t_sipid },
  { "orphans", t_orphans }, { "exit", t_exit }, { "death", t_death }, { "threads", t_threads }, { "leader", t_leader },
  { "setns", t_setns }, { "nested", t_nested }, { "status", t_status }, { "proc", t_proc }, { "reboot", t_reboot }, { "restart", t_restart },
};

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
    if (st) { printf("%s: %s\n", tests[i].name, how(st)); fails++; }
  }
  printf("pidnslife: %d failed\n", fails);
  return fails != 0;
}
