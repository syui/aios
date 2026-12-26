// epoll で待つものを、いくつ起こすか (Linux の fs/eventpoll.c の ep_poll_callback と ep_poll)
//   1. EPOLLEXCLUSIVE で同じ待ち口を見はる 8 つのプロセス: つながり 1 本で起きるのは 1 つ。印がなければ、みな
//   2. いっぺんに 64 本つながっても、みな受けとる
//   3. 読みを待つものと書きを待つもの (どちらも EPOLLEXCLUSIVE): どちらも、自分のできごとで起きる
//   4. 1 つの epoll を 8 つのスレッドが待つ (EPOLLET): できごと 1 つで起きるのは 1 つ。1 つの知らせの数だけ
//   5. 待っているあいだに、まだ読めないものを足しても、起きない
//   6. 8 つのスレッドが待つ epoll に、読めるものが 8 つ同時に: みな受けとる
//   7. 8 つのプロセスが accept() で眠る待ち口: つながり 1 本で起きるのは 1 つ。いっぺんに 64 本でも、みな受けとる
//   8. 行列がいっぱいの AF_UNIX の待ち口に connect で眠るもの: accept でつながり、待ち口が閉じれば ECONNREFUSED
// test/ldiff.sh --root epollherd で Linux とくらべる (root は lo を上げるため)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <net/if.h>
#include <netinet/in.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { N = 8, CONNS = 20 };
static struct { atomic_int woken, took, empty, by[N], ready; } *sh;
static int bad;

static void say(const char *what, int ok, const char *got) {
  printf("%s %s: %s\n", ok ? "ok  " : "FAIL", what, got);
  bad += !ok;
}

static int waiting(int pid) { // epoll_wait で眠っているか
  char f[64];
  snprintf(f, sizeof f, "/proc/%d/stat", pid);
  int d = open(f, O_RDONLY);
  if (d < 0) return 0;
  char s[512] = "";
  (void)!read(d, s, 511), close(d);
  char *p = strrchr(s, ')');
  return p && p[2] == 'S';
}

static long slept(int *pid, int n) { // 眠った数の合計
  long r = 0, v;
  for (int i = 0; i < n; i++) {
    char f[64], l[256];
    snprintf(f, sizeof f, "/proc/%d/status", pid[i]);
    FILE *g = fopen(f, "r");
    while (g && fgets(l, sizeof l, g))
      if (sscanf(l, "voluntary_ctxt_switches: %ld", &v) == 1) r += v;
    if (g) fclose(g);
  }
  return r;
}

static void lo_up(void) {
  int s = socket(AF_INET, SOCK_DGRAM, 0);
  struct ifreq r = { .ifr_name = "lo" };
  if (!ioctl(s, SIOCGIFFLAGS, &r) && !(r.ifr_flags & IFF_UP)) r.ifr_flags |= IFF_UP, ioctl(s, SIOCSIFFLAGS, &r);
  close(s);
}

static void settle(int *pid, int n) {
  for (int k = 0; k < 400; k++) {
    int all = 1;
    for (int i = 0; i < n; i++) all &= waiting(pid[i]);
    if (all) break;
    usleep(500);
  }
  usleep(1000);
}

static int listener(int inet, struct sockaddr_storage *a, socklen_t *l) {
  int s = socket(inet ? AF_INET : AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0);
  memset(a, 0, sizeof *a);
  if (inet) {
    struct sockaddr_in *i = (void *)a;
    i->sin_family = AF_INET, i->sin_addr.s_addr = htonl(INADDR_LOOPBACK), *l = sizeof *i;
  } else {
    struct sockaddr_un *u = (void *)a;
    u->sun_family = AF_UNIX, *l = sizeof(sa_family_t) + 1 + sprintf(u->sun_path + 1, "herd%d", getpid());
  }
  if (bind(s, (void *)a, *l) || listen(s, 128)) perror("listen"), exit(1);
  if (inet) *l = sizeof *a, getsockname(s, (void *)a, l);
  return s;
}

enum { ACCEPT = 1 }; // flags: epoll を使わず、accept() で眠る

static void worker(int s, int i, unsigned flags) {
  if (flags == ACCEPT) {
    fcntl(s, F_SETFL, 0);
    atomic_fetch_add(&sh->ready, 1);
    for (;;) {
      int c = accept(s, 0, 0);
      if (c >= 0) atomic_fetch_add(&sh->woken, 1), atomic_fetch_add(&sh->took, 1), atomic_fetch_add(&sh->by[i], 1), close(c);
    }
  }
  int ep = epoll_create1(0);
  struct epoll_event e = { EPOLLIN | flags, { .fd = s } };
  if (epoll_ctl(ep, EPOLL_CTL_ADD, s, &e)) _exit(1);
  atomic_fetch_add(&sh->ready, 1);
  for (;;) {
    if (epoll_wait(ep, &e, 1, -1) != 1) continue;
    atomic_fetch_add(&sh->woken, 1);
    int c = accept(s, 0, 0);
    if (c >= 0) atomic_fetch_add(&sh->took, 1), atomic_fetch_add(&sh->by[i], 1), close(c);
    else atomic_fetch_add(&sh->empty, 1);
  }
}

static void herd(int inet, unsigned flags, int burst) {
  struct sockaddr_storage a;
  socklen_t l;
  int s = listener(inet, &a, &l), pid[N], c[64];
  memset(sh, 0, sizeof *sh);
  for (int i = 0; i < N; i++) {
    if ((pid[i] = fork()) == 0) worker(s, i, flags);
    while (atomic_load(&sh->ready) <= i) usleep(200);
  }
  settle(pid, N);
  int n = burst ? 64 : CONNS;
  long a0 = slept(pid, N);
  for (int i = 0; i < n; i++) {
    c[i] = socket(a.ss_family, SOCK_STREAM, 0);
    if (connect(c[i], (void *)&a, l)) perror("connect");
    if (!burst) settle(pid, N);
  }
  for (int k = 0; k < 2000 && atomic_load(&sh->took) < n; k++) usleep(1000);
  settle(pid, N);
  a0 = slept(pid, N) - a0;
  for (int i = 0; i < N; i++) kill(pid[i], SIGKILL), waitpid(pid[i], 0, 0);
  for (int i = 0; i < n; i++) close(c[i]);
  close(s);
  char w[100], g[100];
  snprintf(w, sizeof w, "%s, %s%s", inet ? "tcp" : "unix", flags == ACCEPT ? "accept" : flags ? "exclusive" : "shared", burst ? ", 64 at once" : "");
  if (burst) snprintf(g, sizeof g, "%d taken", sh->took);
  else if (flags == ACCEPT) snprintf(g, sizeof g, "%d connections, %d returns, %s", CONNS, sh->woken, a0 <= CONNS + 4 ? "one process a time" : "many processes a time");
  else if (flags) snprintf(g, sizeof g, "%d connections, %d returns, the first one took %d, %s", CONNS, sh->woken, sh->by[0], a0 <= CONNS + 4 ? "one process a time" : "many processes a time");
  else snprintf(g, sizeof g, "%d connections, %s", CONNS, a0 >= CONNS * N ? "every process each time" : "not every process");
  say(w, sh->took == n && (burst || !flags || sh->woken == CONNS && a0 <= CONNS + 4), g);
  if (!burst && !(flags ? a0 <= CONNS + 4 : a0 >= CONNS * N)) printf("     slept %ld times\n", a0);
}

/* 同じソケットの読みと書きを、べつべつに EPOLLEXCLUSIVE で */
static void both(void) {
  int s[2], pid[2];
  socketpair(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0, s);
  char b[4096] = "";
  while (write(s[0], b, sizeof b) > 0) {} // 書けなくしておく
  memset(sh, 0, sizeof *sh);
  for (int i = 0; i < 2; i++) {
    if ((pid[i] = fork()) == 0) {
      int ep = epoll_create1(0);
      struct epoll_event e = { (i ? EPOLLIN : EPOLLOUT) | EPOLLEXCLUSIVE };
      epoll_ctl(ep, EPOLL_CTL_ADD, s[0], &e);
      atomic_fetch_add(&sh->ready, 1);
      if (epoll_wait(ep, &e, 1, 3000) == 1) atomic_store(&sh->by[i], e.events);
      _exit(0);
    }
    while (atomic_load(&sh->ready) <= i) usleep(200);
  }
  settle(pid, 2);
  (void)!write(s[1], "x", 1);
  waitpid(pid[1], 0, 0);
  char g[100];
  int in = sh->by[1], out = sh->by[0];
  while (read(s[1], b, sizeof b) > 0) {}
  waitpid(pid[0], 0, 0);
  snprintf(g, sizeof g, "the reader saw %#x (the writer %#x), then the writer %#x", in, out, sh->by[0]);
  say("a reader and a writer, both exclusive", in == EPOLLIN && !out && sh->by[0] == EPOLLOUT, g);
}

static void backlog(void) {
  struct sockaddr_storage a;
  socklen_t l;
  int s = listener(0, &a, &l), pid[4], c[2];
  listen(s, 0);
  memset(sh, 0, sizeof *sh);
  c[0] = socket(AF_UNIX, SOCK_STREAM, 0);
  connect(c[0], (void *)&a, l); // 1 本で、いっぱい
  for (int i = 0; i < 4; i++)
    if ((pid[i] = fork()) == 0) {
      close(s);
      int r = connect(socket(AF_UNIX, SOCK_STREAM, 0), (void *)&a, l);
      sh->by[i] = r ? errno : -1;
      _exit(0);
    }
  settle(pid, 4);
  int early = 0, in = 0, refused = 0;
  for (int i = 0; i < 4; i++) early += sh->by[i] != 0;
  for (int i = 0; i < 2; i++) {
    c[1] = accept(s, 0, 0);
    for (int k = 0; k < 1000 && in <= i; k++) {
      usleep(1000), in = 0;
      for (int j = 0; j < 4; j++) in += sh->by[j] == -1;
    }
  }
  close(s);
  for (int i = 0; i < 4; i++) waitpid(pid[i], 0, 0), refused += sh->by[i] == ECONNREFUSED;
  char g[100];
  snprintf(g, sizeof g, "%d did not wait, %d got in after 2 accepts, %d refused after the close", early, in, refused);
  say("connect to a full unix listener", !early && in == 2 && refused == 2, g);
}

static int ep, ev[N];
static pid_t tid[N];
static atomic_int up, got;
static void *waiter(void *a) {
  long i = (long)a;
  tid[i] = syscall(SYS_gettid);
  atomic_fetch_add(&up, 1);
  for (;;) {
    struct epoll_event e;
    if (epoll_wait(ep, &e, 1, -1) == 1) atomic_fetch_add(&got, 1);
  }
  return 0;
}

static long switches(void) {
  return slept(tid, N); // (/proc/TID も読める)
}

static void threads(void) {
  char g[100];
  ep = epoll_create1(0);
  int e0 = eventfd(0, EFD_NONBLOCK);
  struct epoll_event e = { EPOLLIN | EPOLLET };
  epoll_ctl(ep, EPOLL_CTL_ADD, e0, &e);
  for (long i = 0; i < N; i++) {
    pthread_t t;
    pthread_create(&t, 0, waiter, (void *)i);
  }
  while (atomic_load(&up) < N) usleep(200);
  usleep(30000);
  long a = switches();
  for (int i = 0; i < CONNS; i++) {
    eventfd_write(e0, 1);
    usleep(3000);
  }
  usleep(20000);
  long n = switches() - a;
  snprintf(g, sizeof g, "%d events, %d returns, %s", CONNS, atomic_load(&got), n <= CONNS + 2 ? "one thread a time" : "many threads a time");
  say("8 threads in one epoll", atomic_load(&got) == CONNS && n <= CONNS + 2, g);
  if (n > CONNS + 2) printf("     %ld switches\n", n);

  a = switches();
  int p[50][2];
  for (int i = 0; i < 50; i++) {
    (void)!pipe(p[i]);
    epoll_ctl(ep, EPOLL_CTL_ADD, p[i][0], &e);
    usleep(500);
  }
  for (int i = 0; i < 50; i++) epoll_ctl(ep, EPOLL_CTL_DEL, p[i][0], 0);
  usleep(20000);
  n = switches() - a;
  say("adding what is not ready", n <= 2, n <= 2 ? "wakes nobody" : "wakes the waiters");
  if (n > 2) printf("     %ld switches\n", n);

  atomic_store(&got, 0);
  e.events = EPOLLIN | EPOLLONESHOT;
  for (int i = 0; i < N; i++) ev[i] = eventfd(1, EFD_NONBLOCK), epoll_ctl(ep, EPOLL_CTL_ADD, ev[i], &e);
  for (int k = 0; k < 1000 && atomic_load(&got) < N; k++) usleep(1000);
  snprintf(g, sizeof g, "%d returns", atomic_load(&got));
  say("8 ready ones added", atomic_load(&got) == N, g);
}

int main(void) {
  setvbuf(stdout, 0, _IONBF, 0);
  signal(SIGPIPE, SIG_IGN);
  lo_up();
  sh = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  for (int inet = 0; inet < 2; inet++) {
    herd(inet, EPOLLEXCLUSIVE, 0);
    herd(inet, 0, 0);
    herd(inet, EPOLLEXCLUSIVE, 1);
    herd(inet, ACCEPT, 0);
    herd(inet, ACCEPT, 1);
  }
  both();
  backlog();
  threads();
  printf("epollherd: %d failed\n", bad);
  _exit(bad != 0);
}
