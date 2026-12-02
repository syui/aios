// cgroup v2 の threaded (Linux の cgroup_enable_threaded ほか) が Linux と同じか:
//   type      cgroup.type に threaded (ほかの言葉は EINVAL、もう一度は ok)、親は domain threaded、threaded の中に作った
//             ものと thread root の domain の子は domain invalid、threaded にできないとき (中にプロセス、親に中のものが
//             いる domain の子、親が domain invalid) は EOPNOTSUPP、根の子は根を thread root にできる (mixable)
//   threads   cgroup.threads でスレッドを移す (同じ domain の中だけ: ほかは EOPNOTSUPP)、domain の cgroup.procs は
//             threaded の子孫のプロセスも見せる、threaded の cgroup.procs は読めない (EOPNOTSUPP) が書ける (プロセスの
//             スレッドをみなそこへ)、/proc/PID/task/TID/cgroup、cgroup.kill は EOPNOTSUPP
//   born      threaded の cgroup のスレッドが作ったスレッドと fork した子はそこに生まれる、clone3 の CLONE_INTO_CGROUP
//             (threaded は ok、domain invalid は EOPNOTSUPP)
//   pids      threaded の cgroup に +pids (スレッドがいても)、domain invalid は EOPNOTSUPP、pids.max でスレッドと fork が
//             EAGAIN
//   revert    threaded の子を消すと domain に戻る、thread root も threaded にできる (子の domain もついていく)
// root で動かす (test/ldiff.sh --root threaded)。pid や tid はじかに出さない。終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <errno.h>
#include <dirent.h>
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
#include <unistd.h>

#define CLONE_INTO_CGROUP 0x200000000ULL

struct clone_args {
  uint64_t flags, pidfd, child_tid, parent_tid, exit_signal, stack, stack_size, tls, set_tid, set_tid_size, cgroup;
};

static const char *M = "/tmp/cgt";
static int bad;

static const char *en(int e) {
  switch (e) {
  case 0: return "ok";
  case EPERM: return "EPERM";
  case ENOENT: return "ENOENT";
  case ESRCH: return "ESRCH";
  case EBADF: return "EBADF";
  case EAGAIN: return "EAGAIN";
  case EACCES: return "EACCES";
  case EBUSY: return "EBUSY";
  case EEXIST: return "EEXIST";
  case EINVAL: return "EINVAL";
  case ENODEV: return "ENODEV";
  case EOPNOTSUPP: return "EOPNOTSUPP";
  case ERANGE: return "ERANGE";
  default: {
    static char b[32];
    snprintf(b, sizeof b, "errno %d", e);
    return b;
  }
  }
}

static const char *rc(int r) { return en(r < 0 ? errno : 0); }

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
  int e = errno;
  close(fd);
  if (n < 0) {
    snprintf(b[k], sizeof b[k], "<read %s>", en(e));
    return b[k];
  }
  b[k][n] = 0;
  return b[k];
}

static void show(const char *what, const char *s) {
  printf("%-44s ", what);
  for (; *s; s++)
    putchar(*s == '\n' ? '|' : *s);
  putchar('\n');
}

static void cat(const char *rel) {
  char w[128];
  snprintf(w, sizeof w, "cat %s", *rel ? rel : ".");
  show(w, rd(path(rel)));
}

static const char *wr_at(const char *p, const char *s) {
  int fd = open(p, O_WRONLY);
  if (fd < 0)
    return en(errno);
  ssize_t n = write(fd, s, strlen(s));
  int e = errno;
  close(fd);
  if (n < 0)
    return en(e);
  return (size_t)n == strlen(s) ? "ok" : "short";
}

static void wr(const char *rel, const char *s) {
  char w[160], v[64];
  int j = 0;
  for (const char *c = s; *c && j < 60; c++)
    v[j++] = *c == '\n' ? '|' : *c;
  v[j] = 0;
  snprintf(w, sizeof w, "write %s '%s'", rel, v);
  printf("%-44s %s\n", w, wr_at(path(rel), s));
}

// pid (か tid) を rel/file へ (who は出す名前)
static void mvf(const char *rel, const char *file, pid_t pid, const char *who) {
  char b[32], w[160], p[300];
  snprintf(b, sizeof b, "%d", pid);
  snprintf(w, sizeof w, "%s %s -> %s", file, who, *rel ? rel : ".");
  snprintf(p, sizeof p, "%s/%s", path(rel), file);
  printf("%-44s %s\n", w, wr_at(p, b));
}

static void mk(const char *rel) {
  char w[160];
  snprintf(w, sizeof w, "mkdir %s", rel);
  printf("%-44s %s\n", w, rc(mkdir(path(rel), 0755)));
}

static void rm(const char *rel) {
  char w[160];
  snprintf(w, sizeof w, "rmdir %s", rel);
  printf("%-44s %s\n", w, rc(rmdir(path(rel))));
}

static void type(const char *rel) {
  char p[300];
  snprintf(p, sizeof p, "%s/cgroup.type", rel);
  cat(p);
}

// 1 つのファイルの行の数と、id の行があるか ("lines N" と "has"/"-")
static void list(const char *rel, const char *file, pid_t id, const char *who) {
  char p[300], w[160];
  snprintf(p, sizeof p, "%s%s%s", rel, *rel ? "/" : "", file);
  const char *s = rd(path(p));
  snprintf(w, sizeof w, "%s %s", *rel ? rel : ".", file);
  if (*s == '<') {
    show(w, s);
    return;
  }
  int n = 0, has = 0;
  for (const char *l = s; *l;) {
    const char *nl = strchr(l, '\n');
    if (!nl)
      nl = l + strlen(l);
    n++;
    if (atoi(l) == id)
      has = 1;
    l = *nl ? nl + 1 : nl;
  }
  // 根はほかのプロセスもいるので、数は出さない
  if (*rel)
    printf("%-44s lines %d, %s %s\n", w, n, who, has ? "in" : "not in");
  else
    printf("%-44s %s %s\n", w, who, has ? "in" : "not in");
}

// /proc/self/task/TID/cgroup (または /proc/PID/cgroup)
static void where(const char *p, const char *who) {
  char w[160];
  snprintf(w, sizeof w, "cgroup of %s", who);
  show(w, rd(p));
}

static void where_tid(pid_t pid, pid_t tid, const char *who) {
  char p[128];
  snprintf(p, sizeof p, "/proc/%d/task/%d/cgroup", pid, tid);
  where(p, who);
}

// pids の数 (current peak events)
static void pids(const char *rel) {
  char p[3][300];
  const char *f[3] = {"pids.current", "pids.peak", "pids.events"};
  char b[512] = "";
  for (int i = 0; i < 3; i++) {
    snprintf(p[i], sizeof p[i], "%s/%s", rel, f[i]);
    const char *s = rd(path(p[i]));
    char t[64];
    snprintf(t, sizeof t, "%s", s);
    t[strcspn(t, "\n")] = 0;
    strcat(b, t);
    if (i < 2)
      strcat(b, " / ");
  }
  char w[128];
  snprintf(w, sizeof w, "pids %s", rel);
  show(w, b);
}

static int cmpstr(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

// ディレクトリの中の名前 (名前の順。1 行に)
static void ls(const char *rel) {
  DIR *d = opendir(path(rel));
  if (!d) {
    printf("ls %-41s <%s>\n", rel, en(errno));
    return;
  }
  char *names[128];
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < 128)
    if (strcmp(e->d_name, ".") && strcmp(e->d_name, ".."))
      names[n++] = strdup(e->d_name);
  closedir(d);
  qsort(names, n, sizeof *names, cmpstr);
  printf("ls %s (%d):", rel, n);
  for (int i = 0; i < n; i++) {
    printf(" %s", names[i]);
    free(names[i]);
  }
  putchar('\n');
}

// 止めておく子 (SIGKILL で終わる)
static pid_t sleeper(void) {
  fflush(stdout);
  pid_t p = fork();
  if (p == 0) {
    for (;;)
      pause();
  }
  return p;
}

static void reap(pid_t p) {
  int st;
  kill(p, SIGKILL);
  waitpid(p, &st, 0);
}

// pids.current が want になるまで待つ (終わったスレッドが片づくのは、join から戻ったあとのこともある)
static void wait_current(const char *rel, const char *want) {
  char p[300];
  snprintf(p, sizeof p, "%s/pids.current", rel);
  for (int i = 0; i < 200 && strcmp(rd(path(p)), want); i++)
    usleep(10000);
}

// cgroup.events の populated が want になるまで待つ (片づけたあと、Linux は少しおくれることがある)
static void wait_pop(const char *rel, int want) {
  char p[300], w[32];
  snprintf(p, sizeof p, "%s/cgroup.events", rel);
  snprintf(w, sizeof w, "populated %d", want);
  for (int i = 0; i < 200 && !strstr(rd(path(p)), w); i++)
    usleep(10000);
}

// ---- 待っているスレッド ----

static volatile int stop;
static volatile pid_t tids[8];

static void *spin(void *a) {
  long i = (long)a;
  tids[i] = syscall(SYS_gettid);
  while (!__atomic_load_n(&stop, __ATOMIC_SEQ_CST))
    usleep(1000);
  return 0;
}

static pthread_t start(long i) {
  pthread_t t;
  tids[i] = 0;
  if (pthread_create(&t, 0, spin, (void *)i)) {
    printf("pthread_create %ld failed\n", i);
    bad++;
    return 0;
  }
  while (!tids[i])
    usleep(1000);
  return t;
}

// 自分のスレッドをもう 1 つ作れるか (作れたらすぐ終わらせる)
static void *quick(void *a) { return a; }

static void try_thread(const char *what) {
  pthread_t t;
  int e = pthread_create(&t, 0, quick, 0);
  if (!e)
    pthread_join(t, 0);
  printf("%-44s %s\n", what, en(e));
}

// fork してすぐ終わる子 (どこに生まれたかを親へ)
static void try_fork(const char *what) {
  int pfd[2];
  if (pipe(pfd) < 0) {
    bad++;
    return;
  }
  fflush(stdout);
  pid_t p = fork();
  if (p == 0) {
    close(pfd[0]);
    const char *s = rd("/proc/self/cgroup");
    if (write(pfd[1], s, strlen(s)) < 0)
      _exit(1);
    _exit(0);
  }
  int e = errno;
  close(pfd[1]);
  char b[256] = "";
  if (p > 0) {
    ssize_t n = read(pfd[0], b, sizeof b - 1);
    b[n > 0 ? n : 0] = 0;
    waitpid(p, 0, 0);
  }
  close(pfd[0]);
  char w[512];
  snprintf(w, sizeof w, "%s", p < 0 ? en(e) : b);
  show(what, w);
}

// clone3 の CLONE_INTO_CGROUP (子はすぐ終わる)
static void into(const char *rel) {
  char w[160];
  snprintf(w, sizeof w, "clone3 into %s", rel);
  int fd = open(path(rel), O_RDONLY | O_DIRECTORY);
  if (fd < 0) {
    printf("%-44s <open %s>\n", w, en(errno));
    return;
  }
  struct clone_args a = {0};
  a.flags = CLONE_INTO_CGROUP;
  a.exit_signal = SIGCHLD;
  a.cgroup = fd;
  fflush(stdout);
  long p = syscall(SYS_clone3, &a, sizeof a);
  if (p == 0)
    _exit(0);
  int e = errno;
  if (p > 0)
    waitpid(p, 0, 0);
  close(fd);
  printf("%-44s %s\n", w, p < 0 ? en(e) : "ok");
}

static void sec_type(void) {
  puts("== type");
  mk("t");
  mk("t/a");
  type("t");
  type("t/a");
  wr("t/a/cgroup.type", "domain");
  wr("t/a/cgroup.type", "threadedx");
  wr("t/a/cgroup.type", "threaded");
  wr("t/a/cgroup.type", " threaded \n");
  type("t");
  type("t/a");
  ls("t/a");
  cat("t/a/cgroup.controllers");
  list("t/a", "cgroup.procs", 0, "-");
  list("t/a", "cgroup.threads", 0, "-");
  cat("t/a/cgroup.stat");
  cat("t/cgroup.stat");
  // threaded の中に作ったものは domain invalid (threaded にすれば使える)
  mk("t/a/b");
  type("t/a/b");
  // thread root の domain の子も domain invalid
  mk("t/d");
  type("t/d");
  mk("t/d/e");
  wr("t/d/e/cgroup.type", "threaded");
  wr("t/d/cgroup.type", "threaded");
  type("t/d");
  type("t/d/e");
  wr("t/d/e/cgroup.type", "threaded");
  type("t/d/e");
  wr("t/a/b/cgroup.type", "threaded");
  type("t/a/b");
  mk("t/x");
  type("t/x");
}

static void sec_fail(void) {
  puts("== fail");
  // 中にプロセスがいるものは threaded にできない
  mk("p");
  pid_t s1 = sleeper();
  mvf("p", "cgroup.procs", s1, "sleeper");
  wr("p/cgroup.type", "threaded");
  type("p");
  // 親に中のものがいる domain の子があれば、ほかの子は threaded にできない
  mk("p/x");
  mk("p/y");
  mvf("p/x", "cgroup.procs", s1, "sleeper");
  wr("p/y/cgroup.type", "threaded");
  type("p");
  type("p/y");
  // 移したあとはできる。こんどは domain の子が domain invalid になる
  mvf("", "cgroup.procs", s1, "sleeper");
  wait_pop("p/x", 0);
  wr("p/y/cgroup.type", "threaded");
  type("p");
  type("p/x");
  type("p/y");
  mvf("p/x", "cgroup.procs", s1, "sleeper");
  mvf("p", "cgroup.procs", s1, "sleeper");
  mvf("p/y", "cgroup.procs", s1, "sleeper");
  type("p");
  list("p", "cgroup.procs", s1, "sleeper");
  list("p/y", "cgroup.procs", s1, "sleeper");
  list("p/y", "cgroup.threads", s1, "sleeper");
  // thread root はタスクがいても子に threaded を足せる
  mk("p/z");
  wr("p/z/cgroup.type", "threaded");
  type("p/z");
  // 中にスレッドがいれば rmdir は EBUSY
  rm("p/y");
  mvf("", "cgroup.procs", s1, "sleeper");
  wait_pop("p/y", 0);
  reap(s1);
  rm("p/z");
  rm("p/y");
  type("p");
  type("p/x");
  rm("p/x");
  rm("p");
  // 根の子: 根は mixable なので、domain の子と threaded の子を両方持てる
  mk("r");
  mk("s");
  wr("r/cgroup.type", "threaded");
  type("r");
  type("s");
  pid_t s2 = sleeper(), s3 = sleeper();
  mvf("r", "cgroup.procs", s2, "sleeper2");
  mvf("s", "cgroup.procs", s3, "sleeper3");
  list("", "cgroup.procs", s2, "sleeper2");
  list("", "cgroup.threads", s2, "sleeper2");
  list("r", "cgroup.procs", s2, "sleeper2");
  list("r", "cgroup.threads", s2, "sleeper2");
  list("s", "cgroup.procs", s3, "sleeper3");
  // スレッドを別の domain へは EOPNOTSUPP、同じ domain (根) へは ok
  mvf("s", "cgroup.threads", s2, "sleeper2");
  mvf("", "cgroup.threads", s2, "sleeper2");
  mvf("r", "cgroup.threads", s2, "sleeper2");
  wr("r/cgroup.kill", "1");
  wr("r/cgroup.kill", "2");
  reap(s2);
  reap(s3);
  wait_pop("r", 0);
  wait_pop("s", 0);
  rm("r");
  rm("s");
}

static void sec_threads(void) {
  puts("== threads");
  pid_t me = getpid();
  // 自分 (このプロセス) を thread root の t へ
  mvf("t", "cgroup.procs", 0, "self");
  pthread_t t1 = start(1), t2 = start(2);
  list("t", "cgroup.procs", me, "self");
  list("t", "cgroup.threads", tids[1], "t1");
  mvf("t/a", "cgroup.threads", tids[1], "t1");
  list("t", "cgroup.threads", tids[1], "t1");
  list("t/a", "cgroup.threads", tids[1], "t1");
  list("t", "cgroup.procs", me, "self");
  list("t/a", "cgroup.procs", me, "self");
  where_tid(me, tids[1], "t1");
  where_tid(me, tids[2], "t2");
  where("/proc/self/cgroup", "self");
  // domain invalid へは移せない、threaded の子孫へは移せる
  mvf("t/x", "cgroup.threads", tids[2], "t2");
  mvf("t/d/e", "cgroup.threads", tids[2], "t2");
  mvf("t/a/b", "cgroup.threads", tids[1], "t1");
  where_tid(me, tids[1], "t1");
  where_tid(me, tids[2], "t2");
  type("t");
  type("t/a");
  cat("t/a/cgroup.events");
  cat("t/a/b/cgroup.events");
  cat("t/d/cgroup.events");
  cat("t/cgroup.events");
  // 中にスレッドがいる threaded は rmdir できない
  rm("t/a/b");
  // cgroup.kill はプロセスのものなので threaded では EOPNOTSUPP
  wr("t/a/b/cgroup.kill", "1");
  // 自分 (はじめのスレッド) だけを threaded へ: /proc/self/cgroup も変わる
  mvf("t/a", "cgroup.threads", 0, "self thread");
  where("/proc/self/cgroup", "self");
  list("t", "cgroup.threads", me, "self");
  list("t", "cgroup.procs", me, "self");
  // threaded のスレッドが作ったスレッドと fork した子は、そこに生まれる
  pthread_t t3 = start(3);
  where_tid(me, tids[3], "t3");
  try_fork("fork from t/a");
  // cgroup.procs に書くと、みなそこへ
  mvf("t/a/b", "cgroup.procs", 0, "self");
  list("t/a/b", "cgroup.threads", tids[2], "t2");
  list("t/a/b", "cgroup.threads", tids[3], "t3");
  list("t/d/e", "cgroup.threads", tids[2], "t2");
  list("t", "cgroup.procs", me, "self");
  cat("t/d/cgroup.events");
  // clone3 の CLONE_INTO_CGROUP
  into("t/a");
  into("t/x");
  into("t/d/e");
  // pids: 根と t に +pids、domain invalid には足せない、threaded にはスレッドがいても足せる
  wr("cgroup.subtree_control", "+pids");
  wr("t/cgroup.subtree_control", "+pids");
  cat("t/x/cgroup.controllers");
  wr("t/x/cgroup.subtree_control", "+pids");
  cat("t/a/cgroup.controllers");
  wr("t/a/cgroup.subtree_control", "+pids");
  cat("t/a/cgroup.subtree_control");
  type("t/a");
  cat("t/a/b/cgroup.controllers");
  pids("t/a");
  pids("t/a/b");
  pids("t/d");
  // スレッドを別の入れものへ: 行き先から上に足して、もとから上を引く (共通の祖先 t は 1 つ多い時がある)
  mvf("t/d", "cgroup.threads", tids[2], "t2");
  pids("t/d");
  pids("t/a");
  pids("t");
  // 同じ入れもの (t/d) の中の t/d/e へ: pids は動かない
  mvf("t/d/e", "cgroup.threads", tids[2], "t2");
  pids("t/d");
  pids("t");
  // プロセスをまるごと t/d へ: t2 は入れものが同じでも、ほかのスレッドが変わるので 1 つずつ数える
  mvf("t/d", "cgroup.procs", 0, "self");
  pids("t/d");
  pids("t/a");
  pids("t");
  mvf("t/a/b", "cgroup.procs", 0, "self");
  pids("t/a/b");
  pids("t/a");
  pids("t/d");
  wr("t/a/b/pids.max", "4");
  try_thread("thread in t/a/b (max 4)");
  try_fork("fork in t/a/b (max 4)");
  pids("t/a/b");
  pids("t/a");
  wr("t/a/b/pids.max", "max");
  try_thread("thread in t/a/b (max)");
  // 自分を根へ戻す
  mvf("", "cgroup.procs", 0, "self");
  __atomic_store_n(&stop, 1, __ATOMIC_SEQ_CST);
  pthread_join(t1, 0);
  pthread_join(t2, 0);
  pthread_join(t3, 0);
  stop = 0;
  wait_pop("t", 0);
  wait_current("t/a", "0\n");
  list("t", "cgroup.procs", me, "self");
  pids("t/a");
  wr("t/a/cgroup.subtree_control", "-pids");
  wr("t/cgroup.subtree_control", "-pids");
}

static void sec_revert(void) {
  puts("== revert");
  // threaded の子をみな消すと、t は domain に戻り、t/x も domain に
  rm("t/a/b");
  rm("t/a");
  type("t");
  rm("t/d/e");
  rm("t/d");
  type("t");
  type("t/x");
  rm("t/x");
  rm("t");
  // thread root も threaded にできる (子の threaded も新しい domain へ)
  mk("u");
  mk("u/v");
  mk("u/w");
  wr("u/v/cgroup.type", "threaded");
  type("u");
  type("u/w");
  wr("u/cgroup.type", "threaded");
  type("u");
  type("u/v");
  type("u/w");
  pthread_t t1 = start(1);
  pid_t me = getpid();
  mvf("u/v", "cgroup.threads", tids[1], "t1");
  where_tid(me, tids[1], "t1");
  mvf("", "cgroup.threads", tids[1], "t1");
  mvf("u/v", "cgroup.threads", tids[1], "t1");
  list("", "cgroup.procs", me, "self");
  list("u", "cgroup.procs", me, "self");
  mvf("", "cgroup.threads", tids[1], "t1");
  __atomic_store_n(&stop, 1, __ATOMIC_SEQ_CST);
  pthread_join(t1, 0);
  stop = 0;
  wait_pop("u", 0);
  rm("u/w");
  rm("u/v");
  rm("u");
  wr("cgroup.subtree_control", "-pids");
}

int main(int argc, char **argv) {
  if (argc > 1 && !strcmp(argv[1], "console")) {
    int c = open("/dev/console", O_WRONLY);
    if (c >= 0)
      dup2(c, 1);
  }
  setvbuf(stdout, 0, _IOLBF, 0);
  if (getuid() != 0) {
    puts("run as root (test/ldiff.sh --root threaded)");
    return 2;
  }
  mkdir(M, 0755);
  printf("%-44s %s\n", "mount cgroup2", rc(mount("none", M, "cgroup2", 0, 0)));
  sec_type();
  sec_fail();
  // スレッドを動かすのは子で (移るのは子だけ: このプロセスの cgroup はそのまま)
  fflush(stdout);
  pid_t k = fork();
  if (k == 0) {
    sec_threads();
    sec_revert();
    fflush(stdout);
    _exit(bad);
  }
  int st = 0;
  waitpid(k, &st, 0);
  if (!WIFEXITED(st) || WEXITSTATUS(st))
    bad++;
  printf("%-44s %s\n", "umount", rc(umount(M)));
  rmdir(M);
  return bad;
}
