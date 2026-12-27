// 名前を引いて調べてから変えるまでのあいだに、その名前をほかの人が取りなおしても、Linux と同じか (root で):
//   unlink   スティッキーなディレクトリ (/tmp の形) で、自分のファイルを消しつづける人がいても、ほかの人のものは消えない
//   rename   自分のものをよそへ動かしつづける人がいても、ほかの人のものは動かない
//   over     自分のものをその名前に上書きしつづける人がいても、ほかの人のものは消えない
//   deleg    消す人たちが、そのファイルの delegation が外れるのを待って眠っているあいだに持ち主が変わったら、待ったあとで
//            調べなおす (Linux の break_deleg_wait のあとの retry_deleg)。F_SETDELEG がなければ飛ばす
//   create   O_EXCL のない open(O_CREAT) は、同じ名前を作って消す人が何人いても EEXIST にも ENOENT にもならない
// Linux はディレクトリの i_rwsem の中で、引く・調べる・変えるを 1 つづきにする。1 行に ok NAME か FAIL NAME、おしまいに
// nametake: N failed
//   nametake [DIR...]   DIR (既定 /tmp) ごとに、その下に nt-PID を作って
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef F_SETDELEG
#define F_SETDELEG 1040
#endif
struct deleg { uint32_t flags; uint16_t type; uint16_t pad; };

enum { BAD = 1001, GOOD = 1002, SECS = 2 };
static int fails;
static const char *label;
static volatile long *seen;  // [0] 持ち主が作れた数 [1] なくなった数 [2] 攻めるほうの変えられた数 [3] しくじり

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static void check(const char *name, int ok) {
  printf("%s %s %s (made %ld, lost %ld, changed %ld, odd %ld)\n", ok ? "ok" : "FAIL", label, name, seen[0], seen[1], seen[2], seen[3]);
  fflush(stdout);
  fails += !ok;
}

static void *idle(void *x) {
  for (;;) pause();
  return x;
}

static pid_t child(int uid) {
  pid_t p = fork();
  if (p) return p;
  prctl(PR_SET_PDEATHSIG, SIGKILL);
  if (uid && (setresgid(uid, uid, uid) || setresuid(uid, uid, uid))) _exit(9);
  return 0;
}

// 表をスレッドと分ける (aios ではロックなしの道に入らない)
static void shared(void) {
  pthread_t t;
  pthread_create(&t, NULL, idle, NULL);
}

static void reap(pid_t *p, int n, double until) {
  while (now() < until) usleep(20000);
  for (int i = 0; i < n; i++) if (p[i] > 0) kill(p[i], SIGKILL);
  for (int i = 0; i < n; i++) if (p[i] > 0) waitpid(p[i], NULL, 0);
}

// SECS 秒たっても、数えるほど (50) 進んでいなければ、進むまで待つ (ほかの仕事で混んだ機械)
enum { ENOUGH = 50 };

static void reap_enough(pid_t *p, int n) {
  double start = now();
  while (now() < start + SECS || ((seen[0] <= ENOUGH || seen[2] <= ENOUGH) && now() < start + 10 * SECS)) usleep(20000);
  reap(p, n, 0);
}

// 持ち主: x を作り、しばらく、その名前がそのファイルのままかを見て、消す
static void owner(void) {
  for (;;) {
    int fd = open("x", O_CREAT | O_EXCL | O_WRONLY, 0600);
    if (fd < 0) continue;
    __atomic_fetch_add(&seen[0], 1, __ATOMIC_RELAXED);
    struct stat a, b;
    fstat(fd, &a);
    int lost = 0;
    for (int i = 0; i < 20 && !lost; i++) lost = stat("x", &b) != 0 || b.st_ino != a.st_ino || fstat(fd, &a) != 0 || a.st_nlink != 1;
    if (unlink("x") != 0) lost = 1;
    if (lost) __atomic_fetch_add(&seen[1], 1, __ATOMIC_RELAXED);
    close(fd);
  }
}

// 攻めるほうの、名前を作って消すだけの人
static void churn(void) {
  for (;;) {
    int fd = open("x", O_CREAT | O_EXCL | O_WRONLY, 0600);
    if (fd < 0) continue;
    close(fd);
    unlink("x");
  }
}

static void clear(void) {
  unlink("x");
  char n[32];
  for (int i = 0; i < 8; i++) snprintf(n, sizeof n, "m%d", i), unlink(n);
  memset((void *)seen, 0, 4096);
}

static void fight(const char *name, int how) {
  clear();
  pid_t p[5];
  if (!(p[0] = child(GOOD))) owner();
  if (!(p[1] = child(BAD))) churn();
  for (int k = 0; k < 2; k++)
    if (!(p[2 + k] = child(BAD))) {
      shared();
      char m[32];
      snprintf(m, sizeof m, "m%d", k);
      for (;;) {
        int r;
        if (how == 0) r = unlink("x");
        else if (how == 1) r = rename("x", m);
        else {
          struct stat st;
          close(open(m, O_CREAT | O_WRONLY, 0600));
          if (stat("x", &st) != 0 || st.st_uid != BAD) continue;  // なければ動かさない: 持ち主が作れるように
          r = rename(m, "x");
          unlink("x");
        }
        if (r == 0) __atomic_fetch_add(&seen[2], 1, __ATOMIC_RELAXED);
      }
    }
  reap_enough(p, 4);
  check(name, seen[0] > ENOUGH && seen[2] > ENOUGH && seen[1] == 0);
}

// 消す人が 6 人、x の delegation が外れるのを待つ。外れたあと、はじめの 1 人が自分のものを消し、持ち主が作りなおす
static void deleg(void) {
  int rounds = 0, skip = 0;
  clear();
  for (int k = 0; k < 6 && !skip; k++) {
    unlink("x");
    int in[2];
    if (pipe(in)) return;
    pid_t p[8];
    if (!(p[0] = child(BAD))) {
      signal(SIGIO, SIG_IGN);
      int fd = open("x", O_CREAT | O_EXCL | O_RDWR, 0600);
      close(fd);
      fd = open("x", O_RDONLY);
      struct deleg d = {0, F_RDLCK, 0};
      char c = fcntl(fd, F_SETDELEG, &d) == 0;
      if (write(in[1], &c, 1) != 1) _exit(1);
      usleep(300000);
      close(fd);
      for (;;) pause();
    }
    char c = 0;
    if (read(in[0], &c, 1) != 1 || !c) skip = 1;
    for (int i = 0; i < 6; i++)
      if (!(p[1 + i] = skip ? -1 : child(BAD))) {
        if (unlink("x") == 0) __atomic_fetch_add(&seen[2], 1, __ATOMIC_RELAXED);
        for (;;) pause();
      }
    if (!(p[7] = skip ? -1 : child(GOOD))) {
      int fd;
      while ((fd = open("x", O_CREAT | O_EXCL | O_WRONLY, 0600)) < 0) ;
      __atomic_fetch_add(&seen[0], 1, __ATOMIC_RELAXED);
      usleep(100000);
      struct stat a;
      if (fstat(fd, &a) != 0 || a.st_nlink != 1) __atomic_fetch_add(&seen[1], 1, __ATOMIC_RELAXED);
      for (;;) pause();
    }
    reap(p, 8, now() + (skip ? 0 : 0.6));
    close(in[0]), close(in[1]);
    rounds++;
  }
  if (skip) printf("ok %s deleg (no F_SETDELEG: skipped)\n", label);
  else check("deleg", seen[0] == rounds && seen[2] == rounds && seen[1] == 0);
}

static void create(void) {
  clear();
  pid_t p[4];
  for (int k = 0; k < 4; k++)
    if (!(p[k] = child(BAD))) {
      if (k & 1) shared();
      for (;;) {
        int fd = open("x", O_CREAT | O_WRONLY, 0600);
        if (fd < 0) seen[3] = errno, __atomic_fetch_add(&seen[1], 1, __ATOMIC_RELAXED);
        else close(fd), __atomic_fetch_add(&seen[0], 1, __ATOMIC_RELAXED);
        if (unlink("x") == 0) __atomic_fetch_add(&seen[2], 1, __ATOMIC_RELAXED);
      }
    }
  reap_enough(p, 4);
  check("create", seen[0] > ENOUGH && seen[2] > ENOUGH && seen[1] == 0);
}

int main(int argc, char **argv) {
  if (geteuid() != 0) {
    printf("nametake: needs root\n");
    return 2;
  }
  umask(0);
  seen = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  char *def[] = {NULL, "/tmp", NULL};
  if (argc < 2) argv = def;
  for (char **d = argv + 1; *d; d++) {
    label = *d;
    char dir[512];
    snprintf(dir, sizeof dir, "%s/nt-%d", *d, (int)getpid());
    // 途中のディレクトリを通れるとはかぎらない (ホーム): 入ってから
    if (mkdir(dir, 0777) || chmod(dir, 01777) || chdir(dir)) {
      printf("FAIL %s setup: %s\n", label, strerror(errno));
      fails++;
      continue;
    }
    fight("unlink", 0);
    fight("rename", 1);
    fight("over", 2);
    deleg();
    create();
    clear();
    if (chdir("/") == 0) rmdir(dir);
  }
  printf("nametake: %d failed\n", fails);
  return fails != 0;
}
