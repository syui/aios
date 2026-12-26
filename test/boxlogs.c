// /proc/ai/why (しくじったわけ) と /proc/ai/crash (落ちたプログラムの記録。スタックの中身も) は、箱 (user や PID の namespace) の中の
// 人には、その箱のものだけ。箱の中のものは、箱を動かした人の uid のままなので、uid だけを見ると、外のその人のものがみな見えた。
// 箱の中でマウントした /proc には、aios だけのものがなく、カーネルの記録 (kmsg) も読めない。
// aios だけの口なので、なければ何もしない (Linux では skipped)
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/wait.h>
#include <unistd.h>

static int fails;

static void ck(const char *what, int got, int want) {
  int ok = got == want;
  fails += !ok;
  printf("%s %s: %d%s\n", ok ? "ok  " : "FAIL", what, got, ok ? "" : " (not what it should be)");
}

// path の中に word があるか
static int has(const char *path, const char *word) {
  static char b[1 << 20];
  int fd = open(path, O_RDONLY);
  size_t n = 0;
  if (fd < 0) return 0;
  for (ssize_t r; n < sizeof b - 1 && (r = read(fd, b + n, sizeof b - 1 - n)) > 0;) n += r;
  close(fd);
  b[n] = 0;
  return strstr(b, word) != 0;
}

// 落ちたものの記録のどれかに word があるか
static int crashed(const char *word) {
  DIR *d = opendir("/proc/ai/crash");
  int hit = 0;
  for (struct dirent *e; d && (e = readdir(d));) {
    char p[300];
    snprintf(p, sizeof p, "/proc/ai/crash/%s", e->d_name);
    if (e->d_name[0] >= '0' && e->d_name[0] <= '9') hit |= has(p, word);
  }
  if (d) closedir(d);
  return hit;
}

// name という名前で、ないものを開こうとして、落ちる
static void leave(const char *name) {
  pid_t c = fork();
  if (!c) {
    char p[100];
    snprintf(p, sizeof p, "/tmp/%s-path", name);
    if (open(p, O_WRONLY) >= 0) _exit(1);
    char self[300];
    ssize_t n = readlink("/proc/self/exe", self, sizeof self - 1);
    self[n > 0 ? n : 0] = 0;
    execl(self, name, "crash", (char *)0);
    _exit(2);
  }
  waitpid(c, 0, 0);
}

static int in_box(int ns, int (*f)(void)) {
  pid_t c = fork();
  if (!c) {
    if (unshare(ns)) _exit(200);
    pid_t d = fork();
    if (!d) _exit(f());
    int st = 0;
    waitpid(d, &st, 0);
    _exit(WIFEXITED(st) ? WEXITSTATUS(st) : 201);
  }
  int st = 0;
  waitpid(c, &st, 0);
  return WIFEXITED(st) ? WEXITSTATUS(st) : 202;
}

// ビット: 1 外のパス、2 外の落ちたもの、4 中のパス、8 中の落ちたもの
static int look(void) {
  leave("boxlogs-in");
  return has("/proc/ai/why", "boxlogs-out-path") | crashed("boxlogs-out") << 1 | has("/proc/ai/why", "boxlogs-in-path") << 2 | crashed("boxlogs-in") << 3;
}

// 自分の /proc をマウントして、aios だけのものがいくつあるか (引く、並べる、kmsg を読む)
static int ours(void) {
  static const char *const name[] = {"ai", "bkl", "strace", "sysstat", "threads"};
  int n = 0, linux_ones = 0;
  if (mount("none", "/", 0, MS_REC | MS_PRIVATE, 0) || mount("proc", "/proc", "proc", 0, 0)) return 100;
  DIR *d = opendir("/proc");
  for (struct dirent *e; d && (e = readdir(d));) {
    for (int i = 0; i < 5; i++) n += !strcmp(e->d_name, name[i]);
    linux_ones += !strcmp(e->d_name, "stat") + !strcmp(e->d_name, "sys") + !strcmp(e->d_name, "1");
  }
  if (d) closedir(d);
  for (int i = 0; i < 5; i++) {
    char p[40];
    snprintf(p, sizeof p, "/proc/%s", name[i]);
    n += !access(p, F_OK);
  }
  return linux_ones != 3 ? 101 : n + 20 * has("/proc/kmsg", " ");
}

int main(int c, char **v) {
  if (c > 1) abort();
  setvbuf(stdout, 0, _IOLBF, 0);
  if (access("/proc/ai/why", R_OK)) {
    printf("boxlogs: skipped (no /proc/ai)\n");
    return 0;
  }
  leave("boxlogs-out");
  ck("outside: my own", has("/proc/ai/why", "boxlogs-out-path") | crashed("boxlogs-out") << 1, 3);
  ck("in a user namespace: only what is in it", in_box(CLONE_NEWUSER, look), 12);
  ck("in a user and a PID namespace: only what is in it", in_box(CLONE_NEWUSER | CLONE_NEWPID, look), 12);
  ck("outside: what was in a box too", has("/proc/ai/why", "boxlogs-in-path") | crashed("boxlogs-in") << 1, 3);
  ck("a /proc of a box: what is only aios's", in_box(CLONE_NEWUSER | CLONE_NEWPID | CLONE_NEWNS, ours), 0);
  if (!getuid()) ck("a /proc of a PID namespace of root's: all of it", in_box(CLONE_NEWPID | CLONE_NEWNS, ours) % 20, 10);
  printf("boxlogs: %d failed\n", fails);
  return fails != 0;
}
