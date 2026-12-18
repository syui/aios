// PID の namespace の中の、端末のジョブの番号 (カーネル: tty.rs の TIOCGPGRP、TIOCSPGRP、TIOCGSID。Linux の
// tty_jobctrl.c の find_vpid と pid_vnr): 中のシェルが中の番号で前のグループを替え、読む。/proc/self/stat の tpgid も。
// グループの先頭が終わって回収されたあと (a | b の a) も、その番号でグループを前に出し、シグナルを送れる
// aibox の部屋の中のシェルが、コマンドを 1 つ動かしたあとに端末を読めなくなっていた
// test/ldiff.sh ttyns で Linux とくらべる (root でない人で)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>

static int bad; // CI (vm-ctests) のため: Linux とちがう答えがあれば 1

static const char *e(long r) { return r < 0 ? strerror(errno) : "ok"; }

static int tpgid(void) {
  char b[512], *p;
  int fd = open("/proc/self/stat", O_RDONLY), v = -9;
  ssize_t n = read(fd, b, sizeof b - 1);
  close(fd);
  b[n < 0 ? 0 : n] = 0;
  if ((p = strrchr(b, ')')))
    sscanf(p + 2, "%*c %*d %*d %*d %*d %d", &v);
  return v;
}

static void front(int t, pid_t want) {
  pid_t g = tcgetpgrp(t);
  int s = tpgid();
  printf("tcgetpgrp %d tpgid %d\n", g, s);
  bad |= g != want || s != want;
}

static void to(const char *what, int t, pid_t g, int want) {
  int r = tcsetpgrp(t, g);
  printf("%s: %s\n", what, e(r));
  bad |= (r < 0 ? errno : 0) != want;
}

static pid_t job(pid_t group) {
  pid_t c = fork();
  if (c == 0) {
    setpgid(0, group);
    signal(SIGTERM, SIG_DFL);
    for (;;)
      pause();
  }
  setpgid(c, group ? group : c);
  return c;
}

static int shell(const char *name) {
  signal(SIGTTOU, SIG_IGN);
  printf("pid %d sid %d\n", getpid(), setsid());
  int t = open(name, O_RDWR);
  if (t < 0)
    return printf("pty: %s\n", e(-1)), 1;
  ioctl(t, TIOCSCTTY, 0);
  printf("tcgetsid %d\n", tcgetsid(t));
  bad |= tcgetsid(t) != getpid();
  front(t, getpid());
  pid_t a = job(0), b = job(a);
  printf("jobs %d %d\n", a, b);
  to("to the job", t, a, 0);
  front(t, a);
  to("back", t, getpgrp(), 0);
  front(t, getpid());
  // 先頭だけ終わって、回収される
  kill(a, SIGKILL);
  waitpid(a, NULL, 0);
  printf("getpgid %d\n", getpgid(b));
  bad |= getpgid(b) != a;
  printf("kill the reaped: %s\n", e(kill(a, 0)));
  to("to the job without its first", t, a, 0);
  front(t, a);
  to("back", t, getpgrp(), 0);
  printf("signal the group: %s\n", e(kill(-a, SIGTERM)));
  int st = 0;
  printf("wait for the group: %d", waitpid(-a, &st, 0));
  printf(" signal %d\n", WIFSIGNALED(st) ? WTERMSIG(st) : 0);
  bad |= !WIFSIGNALED(st) || WTERMSIG(st) != SIGTERM;
  // だれもいなくなった番号と、はじめからない番号
  to("gone", t, a, ESRCH);
  to("never", t, 9999, ESRCH);
  to("negative", t, -5, EINVAL);
  return bad;
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  uid_t u = getuid();
  if (u && unshare(CLONE_NEWUSER))
    return printf("no user namespace: %s\n", e(-1)), 1;
  int m = posix_openpt(O_RDWR | O_NOCTTY);
  grantpt(m);
  unlockpt(m);
  char *name = ptsname(m);
  if (unshare(CLONE_NEWPID | CLONE_NEWNS))
    return printf("no pid namespace: %s\n", e(-1)), 1;
  pid_t one = fork();
  if (one == 0) {
    // /proc も中のものに (tpgid は、読む /proc の namespace の番号)
    mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL);
    mount("proc", "/proc", "proc", 0, NULL);
    pid_t s = fork();
    if (s == 0)
      exit(shell(name));
    int st;
    waitpid(s, &st, 0);
    _exit(WIFEXITED(st) ? WEXITSTATUS(st) : 99);
  }
  int st;
  waitpid(one, &st, 0);
  return WIFEXITED(st) ? WEXITSTATUS(st) : 99;
}
