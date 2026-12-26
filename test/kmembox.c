// 箱 (cgroup v2 の memory) の中のものがカーネルのメモリをためても、箱の memory.max で止まるか (カーネル: heap.rs の札と memcg.rs の
// heap_add、パイプのページ)。箱の中で root でない人が、データグラム、ソケット、パイプ、epoll、inotify のできごと、領域と fork、SysV の
// メッセージ、tmpfs の名前を、上限の 4 倍までためようとする。どれも、箱の中で oom で終わるか、断られるか、捨てられて、memory.peak は
// 上限のあたりまで。箱の外のものは生きていて、終われば返る。root で。Linux でも通る。引数があれば、その名のものだけ
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/msg.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MAX (24l << 20)
#define GOAL (4 * MAX)
static char cg[64] = "/sys/fs/cgroup", box[128];
static int fails;
#define CHECK(c, ...) do { int ok_ = !!(c); fails += !ok_; printf("%s ", ok_ ? "ok  " : "FAIL"); printf(__VA_ARGS__); puts(""); } while (0)

static int put(const char *dir, const char *f, const char *v) {
  char p[256];
  snprintf(p, sizeof p, "%s/%s", dir, f);
  int d = open(p, O_WRONLY), r = d < 0 ? -1 : (int)write(d, v, strlen(v));
  if (d >= 0) close(d);
  return r < 0 ? -errno : 0;
}
static long get(const char *f, const char *key) {
  char p[256], b[8192];
  snprintf(p, sizeof p, "%s/%s", box, f);
  int d = open(p, O_RDONLY), n = d < 0 ? 0 : (int)read(d, b, sizeof b - 1);
  if (d >= 0) close(d);
  b[n > 0 ? n : 0] = 0;
  if (!key) return n > 0 ? atol(b) : -1;
  char want[64];
  snprintf(want, sizeof want, "\n%s ", key);
  if (!strncmp(b, want + 1, strlen(want) - 1)) return atol(b + strlen(want) - 1);
  char *at = strstr(b, want);
  return at ? atol(at + strlen(want)) : -1;
}

// 外から memory.stat を見られるように、上限の 1/16 ごとに少し休む
static void pace(long sum) {
  static long last;
  if (sum - last >= MAX / 16) last = sum, usleep(5000);
}

// ためるもの: 断られたら errno を、GOAL までいけたら 0 を返す
static int dgram(void) {
  static char b[1000];
  for (long sum = 0; sum < GOAL;) {
    int s[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0, s)) return errno;
    while (send(s[0], b, sizeof b, 0) > 0) pace(sum += sizeof b);
    if (errno != EAGAIN) return errno;
  }
  return 0;
}
static int sockets(void) {
  for (long i = 0; i < GOAL / 1000; i++) {
    if (socket(AF_INET, i & 1 ? SOCK_STREAM : SOCK_DGRAM, 0) < 0) return errno;
    pace(i * 1000);
  }
  return 0;
}
static int pipes(void) {
  static char b[65536];
  for (long sum = 0; sum < GOAL; sum += sizeof b) {
    int p[2];
    if (pipe2(p, O_NONBLOCK)) return errno;
    if (write(p[1], b, sizeof b) < 0) return errno;
    pace(sum);
  }
  return 0;
}
static int epolls(void) {
  int f[1000];
  for (int i = 0; i < 1000; i++) if ((f[i] = eventfd(0, 0)) < 0) return errno;
  for (long k = 0; k < GOAL / 100000; k++) {
    int e = epoll_create1(0);
    if (e < 0) return errno;
    for (int i = 0; i < 1000; i++) if (epoll_ctl(e, EPOLL_CTL_ADD, f[i], &(struct epoll_event){.events = EPOLLIN})) return errno;
    pace(k * 100000);
  }
  return 0;
}
static int inotifies(void) {
  char d[] = "/tmp/kmembox.XXXXXX", a[400], b[400];
  if (!mkdtemp(d)) return errno;
  int n = snprintf(a, sizeof a, "%s/", d);
  memset(a + n, 'a', 200), a[n + 200] = 0;
  strcpy(b, a), b[n] = 'b';
  close(open(a, O_CREAT | O_WRONLY, 0600));
  int m = 0;
  for (; m < 100; m++) {
    int i = inotify_init1(IN_NONBLOCK);
    if (i < 0 || inotify_add_watch(i, d, IN_MOVE) < 0) break;
  }
  for (long sum = 0; sum < 2 * GOAL; pace(sum += m * 2 * 220)) if (rename(a, b) || rename(b, a)) return errno;
  unlink(a), rmdir(d);
  return m < 50 ? 1 : 0;
}
static int areas(void) {
  // となりどうしがつながらない領域を 2 万こ、それを写した子を (子は待つだけ。終わりは親が殺されたとき)
  char *p = mmap(0, 40000 * 4096l, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
  if (p == MAP_FAILED) return errno;
  pid_t me = getpid();
  for (int i = 0; i < 20000; i++) if (mprotect(p + i * 8192l, 4096, PROT_READ)) return errno;
  for (int i = 0; i < GOAL / (40000 * 100l) + 20; i++) {
    pid_t c = fork();
    if (c < 0) return errno;
    if (!c) for (prctl(PR_SET_PDEATHSIG, SIGKILL); getppid() == me;) pause();
    if (!c) _exit(0);
    usleep(5000);
  }
  return 0;
}
static int messages(void) {
  static struct { long t; char b[8192]; } m = {1};
  for (long sum = 0; sum < GOAL;) {
    int q = msgget(IPC_PRIVATE, 0600);
    if (q < 0) return errno;
    while (!msgsnd(q, &m, sizeof m.b, IPC_NOWAIT)) pace(sum += sizeof m.b);
    if (errno != EAGAIN) return errno;
  }
  return 0;
}
static int names(void) {
  char d[] = "/tmp/kmembox.XXXXXX", p[400];
  if (!mkdtemp(d)) return errno;
  for (long i = 0; i < GOAL / 1000; i++) {
    snprintf(p, sizeof p, "%s/%0200ld", d, i);
    if (mknod(p, S_IFREG | 0600, 0)) return errno;
    pace(i * 1000);
  }
  return 0;
}

// 殺されて消せなかった名前を
static void clean(void) {
  DIR *t = opendir("/tmp");
  for (struct dirent *e; t && (e = readdir(t));) {
    char p[300];
    if (strncmp(e->d_name, "kmembox.", 8)) continue;
    snprintf(p, sizeof p, "/tmp/%s", e->d_name);
    DIR *d = opendir(p);
    for (struct dirent *f; d && (f = readdir(d));) unlinkat(dirfd(d), f->d_name, 0);
    if (d) closedir(d);
    rmdir(p);
  }
  if (t) closedir(t);
}

static const struct { const char *name; int (*f)(void); } kinds[] = {
  {"dgram", dgram}, {"sockets", sockets}, {"pipes", pipes}, {"epolls", epolls}, {"inotifies", inotifies}, {"areas", areas}, {"messages", messages}, {"names", names},
};

static void one(int k) {
  char v[32];
  snprintf(v, sizeof v, "%ld", MAX);
  if (mkdir(box, 0755)) { CHECK(0, "%s: mkdir: %s", kinds[k].name, strerror(errno)); return; }
  put(box, "memory.swap.max", "0");
  put(box, "memory.oom.group", "1");
  int e = put(box, "memory.max", v);
  if (e) { CHECK(0, "%s: memory.max: %s", kinds[k].name, strerror(-e)); return; }
  volatile int *go = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  pid_t c = fork();
  if (!c) {
    // (眠らずに待つ: 走っているあいだに移されても、移ったあとに取るものは箱のもの)
    if (setgid(1000) || setuid(1000)) _exit(99);
    while (!*go);
    int r = kinds[k].f();
    // (止まったところで、しばらく持ったまま)
    usleep(200000);
    _exit(r);
  }
  snprintf(v, sizeof v, "%d", c);
  usleep(20000), put(box, "cgroup.procs", v);
  *go = 1, munmap((void *)go, 4096);
  long kernel = 0, t0 = time(0);
  int st = -1;
  while (waitpid(c, &st, WNOHANG) == 0 && time(0) - t0 < 60) {
    long n = get("memory.stat", "kernel");
    if (n > kernel) kernel = n;
    usleep(5000);
  }
  if (st == -1) kill(c, SIGKILL), waitpid(c, 0, 0);
  long peak = get("memory.peak", 0), kills = get("memory.events", "oom_kill");
  char how[64];
  if (st == -1) snprintf(how, sizeof how, "did not end");
  else if (WIFSIGNALED(st)) snprintf(how, sizeof how, "signal %d", WTERMSIG(st));
  else snprintf(how, sizeof how, "%s", WEXITSTATUS(st) ? strerror(WEXITSTATUS(st)) : "all went in");
  // みな入ったと言えるのは、あふれたぶんを捨てる inotify だけ
  int ended = st != -1 && (WIFSIGNALED(st) ? WTERMSIG(st) == SIGKILL && kills > 0 : WEXITSTATUS(st) == ENOMEM || WEXITSTATUS(st) == ENOBUFS || WEXITSTATUS(st) == ENOSPC || (kinds[k].f == inotifies && !WEXITSTATUS(st)));
  CHECK(ended, "%s: %s, %ld oom kills", kinds[k].name, how, kills);
  CHECK(peak > MAX / 2 && peak < MAX + (4 << 20), "%s: at most %ld KiB of %ld", kinds[k].name, peak >> 10, MAX >> 10);
  CHECK(kernel > MAX / 4, "%s: %ld KiB of it the kernel's", kinds[k].name, kernel >> 10);
  // のこるもの: SysV のメッセージと tmpfs の名前は、消すまで。ほかは返る
  if (kinds[k].f == messages) for (int i = 0, q; i < 32768; i++) if ((q = msgctl(i, MSG_STAT, &(struct msqid_ds){0})) >= 0) msgctl(q, IPC_RMID, 0);
  if (kinds[k].f == names) clean();
  long now = -1;
  for (int i = 0; i < 300 && (now = get("memory.current", 0)) > 3 << 20; i++) usleep(10000);
  CHECK(now >= 0 && now <= 3 << 20, "%s: %ld KiB left after it", kinds[k].name, now >> 10);
  int gone = -1;
  for (int i = 0; i < 300 && (gone = rmdir(box)); i++) usleep(10000);
  CHECK(!gone, "%s: rmdir", kinds[k].name);
}

int main(int argc, char **argv) {
  setvbuf(stdout, 0, _IOLBF, 0);
  if (access("/sys/fs/cgroup/cgroup.controllers", R_OK)) {
    strcpy(cg, "/tmp/kmembox-cg");
    mkdir("/tmp", 01777), chmod("/tmp", 01777), mkdir(cg, 0755);
    if (mount("cgroup2", cg, "cgroup2", 0, 0)) return perror("mount cgroup2"), 1;
  }
  int e = put(cg, "cgroup.subtree_control", "+memory");
  if (e) return printf("FAIL +memory: %s\n", strerror(-e)), 1;
  snprintf(box, sizeof box, "%s/kmembox", cg);
  setrlimit(RLIMIT_NOFILE, &(struct rlimit){60000, 60000});
  setrlimit(RLIMIT_SIGPENDING, &(struct rlimit){RLIM_INFINITY, RLIM_INFINITY});
  // 箱の外の、root でない人 (いちばん先に殺されそうに)
  pid_t out = fork();
  if (!out) {
    put("/proc/self", "oom_score_adj", "1000");
    if (setgid(1000) || setuid(1000)) _exit(1);
    for (;;) pause();
  }
  for (unsigned k = 0; k < sizeof kinds / sizeof *kinds; k++) if (argc < 2 || !strcmp(argv[1], kinds[k].name)) one(k);
  CHECK(waitpid(out, 0, WNOHANG) == 0, "the one outside is alive");
  kill(out, SIGKILL), waitpid(out, 0, 0);
  if (strcmp(cg, "/sys/fs/cgroup")) umount(cg), rmdir(cg);
  printf("kmembox: %d failed\n", fails);
  return fails != 0;
}
