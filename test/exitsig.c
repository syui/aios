// clone の CLONE_PARENT と、終わりのシグナル (exit_signal: SIGCHLD でないものと 0、__WCLONE と __WALL、exec でもどる)。
// 代表のスレッド (main) だけが先に終わったあと (test/leaderexit.c) の /proc、シグナル、futex、tracer のいる終わりも
// test/ldiff.sh exitsig で Linux とくらべる。CI (vm-ctests) では、want とちがえば 1
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;
static const char *e(long r) { return r < 0 ? strerrorname_np(errno) : "0"; }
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
static int tid(void) { return syscall(SYS_gettid); }
static int pfd[2];
static void put(const char *s) { if (write(pfd[1], s, strlen(s))) {} }

// /proc/PID/status の行 (なければ "none")
static const char *line(int pid, const char *key) {
  static char b[4][80];
  static int at;
  char f[64], l[256], *o = b[at++ & 3];
  strcpy(o, "none");
  snprintf(f, sizeof f, "/proc/%d/status", pid);
  FILE *h = fopen(f, "r");
  while (h && fgets(l, sizeof l, h))
    if (!strncmp(l, key, strlen(key)) && l[strlen(key)] == ':') {
      l[strcspn(l, "\n")] = 0;
      snprintf(o, 80, "%s", l + strlen(key) + 2);
    }
  if (h) fclose(h);
  return o;
}

// 子で f を動かして、終わりかた。stdout は同じ
static int run(void (*f)(void)) {
  int st = 0;
  pid_t p = fork();
  if (!p) { f(); _exit(99); }
  waitpid(p, &st, 0);
  return st;
}

// main を先に終わらせて、スレッドが f
static void *(*body)(void *);
static void lead(void *(*f)(void *), int code) {
  pthread_t t;
  pthread_create(&t, 0, f, 0);
  (void)body;
  syscall(SYS_exit, code);
}

static void *w_return(void *a) { (void)a; nap(80); put("worked"); return 0; }
static void *w_code(void *a) { (void)a; nap(50); put("worked"); syscall(SYS_exit, 6); return 0; }
static void *w_exit(void *a) { (void)a; nap(50); put("worked"); exit(5); }
static void *w_wait(void *a) { (void)a; nap(5000); return 0; }
static void c_code(void) { lead(w_code, 3); }
static void c_exit(void) { lead(w_exit, 3); }
static void c_wait(void) { lead(w_wait, 3); }
static void c_pthread(void) { pthread_t t; pthread_create(&t, 0, w_return, 0); pthread_exit(0); }

static const char *said(void) {
  static char b[80];
  fcntl(pfd[0], F_SETFL, O_NONBLOCK);
  int n = read(pfd[0], b, sizeof b - 1);
  b[n < 0 ? 0 : n] = 0;
  return b;
}

static void t_basic(void) {
  // 終わりの番号は、最後のスレッドのもの (synchronize_group_exit)
  int st = run(c_code);
  T("the last thread ends: worked, exit 6", "the last thread ends: %s, %s", said(), how(st));
  st = run(c_exit);
  T("a thread calls exit(5): worked, exit 5", "a thread calls exit(5): %s, %s", said(), how(st));
  st = run(c_pthread);
  T("pthread_exit in main: worked, exit 0", "pthread_exit in main: %s, %s", said(), how(st));
}

static void t_seen(void) {
  pid_t p = fork();
  if (!p) c_wait();
  nap(80);
  int st = 0;
  T("alive: 0", "alive: %d", waitpid(p, &st, WNOHANG));
  T("State Z (zombie), Threads 2", "State %s, Threads %s", line(p, "State"), line(p, "Threads"));
  T("kill 0: 0", "kill 0: %s", e(kill(p, 0)));
  T("tgkill the leader: 0", "tgkill the leader: %s", e(syscall(SYS_tgkill, p, p, SIGTERM)));
  nap(30);
  T("still alive: 0", "still alive: %d", waitpid(p, &st, WNOHANG));
  int fd = syscall(SYS_pidfd_open, p, 0);
  struct pollfd pf = { fd, POLLIN, 0 };
  T("pidfd: 0 0", "pidfd: %s %d", e(fd), poll(&pf, 1, 0));
  long r = ptrace(PTRACE_SEIZE, p, 0, 0);
  T("ptrace the leader: EPERM", "ptrace the leader: %s", e(r));
  kill(p, SIGTERM);
  int w = waitpid(p, &st, 0) == p;  // 引数の中で待つと、how(st) が先のことがある (x86_64 の gcc)
  T("SIGTERM: 1 signal 15", "SIGTERM: %d %s", w, how(st));
}

// /proc の中に name があるか
static int in_dir(const char *dir, const char *name) {
  DIR *d = opendir(dir);
  struct dirent *e;
  int r = 0;
  while (d && (e = readdir(d))) r |= !strcmp(e->d_name, name);
  if (d) closedir(d);
  return r;
}
static void *w_self(void *a) {
  (void)a;
  char l[64], want[64];
  int n = readlink("/proc/thread-self", l, sizeof l - 1);
  l[n < 0 ? 0 : n] = 0;
  snprintf(want, sizeof want, "%d/task/%d", getpid(), tid());
  T("/proc/thread-self: 1 1", "/proc/thread-self: %d %d", !strcmp(l, want), in_dir("/proc", "thread-self"));
  return 0;
}
static void t_proc(void) {
  pthread_t t;
  pthread_create(&t, 0, w_self, 0);
  pthread_join(t, 0);
  // 回収していないゾンビも並びに
  char me[20];
  pid_t p = fork();
  if (!p) _exit(0);
  nap(30);
  snprintf(me, sizeof me, "%d", p);
  T("a zombie in /proc: 1, Z (zombie), Threads 1", "a zombie in /proc: %d, %s, Threads %s", in_dir("/proc", me), line(p, "State"), line(p, "Threads"));
  waitpid(p, 0, 0);
  T("reaped: 0", "reaped: %d", in_dir("/proc", me));
}

static void t_kill(void) {
  pid_t p = fork();
  if (!p) c_wait();
  nap(60);
  int st;
  kill(p, SIGSTOP);
  int r = waitpid(p, &st, WUNTRACED) == p;
  T("SIGSTOP: 1 stop 19", "SIGSTOP: %d %s", r, how(st));
  kill(p, SIGCONT);
  r = waitpid(p, &st, WCONTINUED) == p;
  T("SIGCONT: 1 cont", "SIGCONT: %d %s", r, how(st));
  kill(p, SIGKILL);
  r = waitpid(p, &st, 0) == p;
  T("SIGKILL: 1 signal 9", "SIGKILL: %d %s", r, how(st));
}

// ハンドラは、のこったスレッドで
static volatile int by;
static void h_note(int s) { (void)s; by = tid(); }
static void *w_handler(void *a) {
  (void)a;
  int me = tid();
  nap(30);
  for (int i = 0; i < 50 && !by; i++) nap(10);
  T("the handler runs in the thread: 1", "the handler runs in the thread: %d", by == me);
  // 代表が先に終わっていても、子は作れて待てる。getpid は変わらない
  int st;
  pid_t c = fork();
  if (!c) _exit(getppid() == getpid() ? 1 : 0);
  int r = waitpid(c, &st, 0);
  T("fork and wait: 1 exit 0", "fork and wait: %d %s", r == c, how(st));
  T("getpid: 1", "getpid: %d", getpid() != me);
  exit(bad);
}
static void c_handler(void) {
  struct sigaction a = { .sa_handler = h_note };
  sigaction(SIGUSR1, &a, 0);
  lead(w_handler, 0);
}
// 代表が先に受けていた (ブロックしていた) ものは、のこったスレッドへ
static void *w_unblock(void *a) {
  (void)a;
  nap(40);
  sigset_t s;
  sigemptyset(&s);
  sigaddset(&s, SIGUSR1);
  pthread_sigmask(SIG_UNBLOCK, &s, 0);
  T("a signal the leader had: 1", "a signal the leader had: %d", by == tid());
  exit(bad);
}
static void c_unblock(void) {
  struct sigaction a = { .sa_handler = h_note };
  sigaction(SIGUSR1, &a, 0);
  sigset_t s;
  sigemptyset(&s);
  sigaddset(&s, SIGUSR1);
  pthread_sigmask(SIG_BLOCK, &s, 0);
  kill(getpid(), SIGUSR1);
  lead(w_unblock, 0);
}
static void t_signals(void) {
  pid_t p = fork();
  if (!p) c_handler();
  nap(60);
  kill(p, SIGUSR1);
  int st;
  waitpid(p, &st, 0);
  T("exit 0", "%s", how(st));
  T("exit 0", "%s", how(run(c_unblock)));
}

// のこったスレッドが exec すれば、代表の番号で新しいプログラムに
static void *w_exec(void *a) {
  (void)a;
  nap(40);
  char me[20];
  snprintf(me, sizeof me, "%d", getpid());
  // /proc/self/exe は、Linux では終わった代表のものなので ENOENT
  execl("/proc/thread-self/exe", "leaderexit", "execed", me, NULL);
  _exit(98);
}
static void c_exec(void) { lead(w_exec, 0); }
static void t_exec(void) { T("exit 0", "%s", how(run(c_exec))); }

// 代表の clear_child_tid、mutex (robust) は、代表が終わったときに
static pthread_mutex_t rm;
static void *w_robust(void *a) {
  (void)a;
  nap(40);
  int r = pthread_mutex_lock(&rm);
  T("the leader's robust mutex: EOWNERDEAD", "the leader's robust mutex: %s", r ? strerrorname_np(r) : "0");
  pthread_mutex_consistent(&rm);
  pthread_mutex_unlock(&rm);
  exit(bad);
}
static void c_robust(void) {
  pthread_mutexattr_t m;
  pthread_mutexattr_init(&m);
  pthread_mutexattr_setrobust(&m, PTHREAD_MUTEX_ROBUST);
  pthread_mutex_init(&rm, &m);
  pthread_mutex_lock(&rm);
  lead(w_robust, 0);
}
static int word = 1;
static void *w_tid(void *a) {
  (void)a;
  nap(40);
  T("clear_child_tid: 0", "clear_child_tid: %d", word);
  exit(bad);
}
static void c_tid(void) { syscall(SYS_set_tid_address, &word); lead(w_tid, 0); }
static void t_futex(void) {
  T("exit 0", "%s", how(run(c_robust)));
  T("exit 0", "%s", how(run(c_tid)));
}

// たくさんのスレッド: 数え終わってから終わる
static int left = 8, sum;
static void *w_count(void *a) {
  for (int i = 0; i < 20; i++) { nap(1 + (long)a % 3); __sync_fetch_and_add(&sum, 1); }
  if (__sync_sub_and_fetch(&left, 1) == 0) { char b[20]; snprintf(b, sizeof b, "%d", sum); put(b); }
  return 0;
}
static void c_many(void) {
  pthread_t t;
  for (long i = 0; i < 8; i++) pthread_create(&t, 0, w_count, (void *)i);
  syscall(SYS_exit, 0);
}
static void t_many(void) {
  int ok = 0;
  for (int i = 0; i < 6; i++) { int st = run(c_many); ok += !st && !strcmp(said(), "160"); }
  T("8 threads after main: 6", "8 threads after main: %d", ok);
}

// ---- clone の CLONE_PARENT と exit_signal ----

static volatile int got;
static void h_got(int s) { got = s; }
static long rawclone(long flags) { return syscall(SYS_clone, flags, 0, 0, 0, 0); }

static void t_parent(void) {
  // 孫のはずのものが、兄弟になる
  int me = getpid();
  pid_t c = fork();
  if (!c) {
    long g = rawclone(CLONE_PARENT | SIGCHLD);
    if (!g) _exit(getppid() == me ? 21 : 22);
    int r = waitpid(g, 0, 0);
    T("not its child: ECHILD", "not its child: %s", e(r));
    _exit(20 + 2 * bad);
  }
  int a = 0, b = 0, st;
  pid_t w;
  while ((w = wait(&st)) > 0) { if (w == c) a = WEXITSTATUS(st); else b = WEXITSTATUS(st); }
  T("CLONE_PARENT: 20 21", "CLONE_PARENT: %d %d", a, b);
}

static void t_exitsig(void) {
  struct sigaction a = { .sa_handler = h_got };
  sigaction(SIGUSR1, &a, 0);
  sigaction(SIGCHLD, &a, 0);
  long c = rawclone(SIGUSR1);
  if (!c) _exit(4);
  nap(40);
  T("exit_signal 10: 10", "exit_signal 10: %d", got);
  int st = 0, r = waitpid(c, &st, 0);
  T("plain wait: ECHILD", "plain wait: %s", e(r));
  r = waitpid(c, &st, __WCLONE);
  T("__WCLONE: 1 exit 4", "__WCLONE: %d %s", r == c, how(st));
  got = 0;
  c = rawclone(0);
  if (!c) _exit(6);
  nap(40);
  T("exit_signal 0: 0", "exit_signal 0: %d", got);
  r = waitpid(-1, &st, 0);
  T("plain wait: ECHILD", "plain wait: %s", e(r));
  r = waitpid(-1, &st, __WALL);
  T("__WALL: 1 exit 6", "__WALL: %d %s", r == c, how(st));
  c = fork();
  if (!c) _exit(7);
  r = waitpid(c, &st, __WCLONE);
  T("__WCLONE for a fork: ECHILD", "__WCLONE for a fork: %s", e(r));
  while (waitpid(c, &st, 0) < 0 && errno == EINTR);
  T("a fork: 17 exit 7", "a fork: %d %s", got, how(st));
  // exec すると SIGCHLD に
  got = 0;
  c = rawclone(SIGUSR1);
  if (!c) { execl("/proc/self/exe", "leaderexit", "exit8", NULL); _exit(97); }
  for (int i = 0; i < 100 && !got; i++) nap(10);
  while ((r = waitpid(c, &st, 0)) < 0 && errno == EINTR);
  T("after exec: 17 exit 8", "after exec: %d %s", got, how(st));
  // SIGCHLD を無視していても、ほかのシグナルの子は残る
  signal(SIGCHLD, SIG_IGN);
  c = rawclone(SIGUSR1);
  if (!c) _exit(9);
  nap(30);
  r = waitpid(c, &st, __WALL);
  T("with SIGCHLD ignored: 1 exit 9", "with SIGCHLD ignored: %d %s", r == c, how(st));
}

// ---- 親でない tracer がいる子の終わり: 先に tracer が受けとり、親に見えるのはそのあと (exit_notify と wait_task_zombie) ----

static void h_count(int s) { (void)s; got++; }
static void traced(int how_) {  // 0: tracer が wait する、1: しないまま終わる、2: 親は SIGCHLD を無視
  int c1[2], t1[2], t2[2], st = 0;
  char b;
  struct sigaction a = { .sa_handler = how_ == 2 ? SIG_IGN : h_count, .sa_flags = SA_RESTART };
  sigaction(SIGCHLD, &a, 0);
  if (pipe(c1) || pipe(t1) || pipe(t2)) exit(3);
  pid_t c = fork();
  if (!c) { close(c1[1]); read(c1[0], &b, 1); _exit(3); }
  prctl(PR_SET_PTRACER, PR_SET_PTRACER_ANY, 0, 0, 0);
  pid_t t = fork();
  if (!t) {
    signal(SIGCHLD, SIG_DFL);
    close(c1[1]);
    if (ptrace(PTRACE_SEIZE, c, 0, 0)) { printf("seize: %s\n", e(-1)); _exit(9); }
    write(t1[1], "x", 1);
    read(t2[0], &b, 1);
    if (how_ != 1) { st = 0; if (waitpid(c, &st, __WALL) != c || WEXITSTATUS(st) != 3) _exit(8); }
    write(t1[1], "x", 1);
    read(t2[0], &b, 1);
    _exit(0);
  }
  close(t1[1]);
  read(t1[0], &b, 1);
  got = 0;
  close(c1[1]);
  nap(50);
  int r = waitpid(c, &st, WNOHANG);
  T("not yet: 0, SIGCHLD 0", "not yet: %d, SIGCHLD %d", r, got);
  write(t2[1], "x", 1);
  read(t1[0], &b, 1);
  if (how_ == 1) { r = waitpid(c, &st, WNOHANG); T("still: 0", "still: %d", r); }
  if (how_ != 1) nap(20);
  int g = got;
  write(t2[1], "x", 1);
  r = waitpid(c, &st, 0);
  if (how_ == 2) T("gone by itself: ECHILD", "gone by itself: %s", e(r));
  else T("then: 1 exit 3", "then: %d %s", r == c, how(st));
  if (!how_) T("SIGCHLD 1", "SIGCHLD %d", g);
  r = waitpid(t, &st, 0);
  if (how_ != 2) T("the tracer: 1 exit 0", "the tracer: %d %s", r == t, how(st));
}
static void t_traced(void) {
  for (int i = 0; i < 3; i++) traced(i);
}

static const struct { const char *name; void (*f)(void); } tests[] = {
  { "basic", t_basic }, { "seen", t_seen }, { "proc", t_proc }, { "kill", t_kill }, { "signals", t_signals }, { "exec", t_exec },
  { "futex", t_futex }, { "many", t_many }, { "parent", t_parent }, { "exitsig", t_exitsig }, { "traced", t_traced },
};

int main(int argc, char **argv) {
  int fails = 0;
  setvbuf(stdout, 0, _IONBF, 0);
  if (argc > 1 && !strcmp(argv[1], "exit8")) return 8;
  if (argc > 2 && !strcmp(argv[1], "execed")) {
    T("exec by the thread: the same pid 1, one thread 1", "exec by the thread: the same pid %d, one thread %s", getpid() == atoi(argv[2]) && getpid() == tid(), line(getpid(), "Threads"));
    return bad;
  }
  if (pipe2(pfd, O_CLOEXEC)) return 2;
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
  printf("exitsig: %d failed\n", fails);
  return fails != 0;
}
