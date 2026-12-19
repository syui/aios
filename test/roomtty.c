// aibox shell の端末 (user/src/lib/room.rs の pty と carry): 外の端末につないでキーを打ち、部屋の中のものが受けとるか
//   roomtty ROOM   (aibox-room.py が aios の中で動かす。部屋は先に作っておく。- なら、くらべるために、部屋でなくじかに sh)
#define _GNU_SOURCE
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

static int fails, m, s;
static char buf[1 << 20];
static size_t have;
static void check(const char *name, int ok) {
  printf("%s %s\n", ok ? "ok" : "FAIL", name);
  if (!ok) {
    printf("  %.*s\n", have > 400 ? 400 : (int)have, buf + (have > 400 ? have - 400 : 0));
    fails++;
  }
}
static long now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}
static void type(const char *k) {
  have = 0;
  if (write(m, k, strlen(k)) < 0)
    perror("write");
}
// want が出るまで読む
static int expect(const char *want, int ms) {
  for (long end = now() + ms; now() < end;) {
    if (memmem(buf, have, want, strlen(want)))
      return 1;
    struct pollfd p = {m, POLLIN, 0};
    if (poll(&p, 1, end - now()) > 0) {
      if (have > sizeof buf / 2)
        have = 0;
      ssize_t n = read(m, buf + have, sizeof buf - have);
      if (n <= 0)
        return 0;
      have += n;
    }
  }
  return 0;
}
static pid_t start(const char *room) {
  pid_t p = fork();
  if (p == 0) {
    setsid();
    for (int i = 0; i < 3; i++)
      dup2(s, i);
    ioctl(0, TIOCSCTTY, 0);
    close(m);
    close(s);
    if (!strcmp(room, "-"))
      execlp("sh", "sh", NULL);
    execlp("aibox", "aibox", "shell", room, "--", "sh", NULL);
    _exit(127);
  }
  return p;
}
static int ended(pid_t p, int ms) {
  int st;
  for (long end = now() + ms; now() < end; usleep(20000)) {
    if (waitpid(p, &st, WNOHANG) == p)
      return st;
    expect("\x01none", 10);
  }
  return -1;
}

int main(int c, char **v) {
  if (c != 2)
    return 2;
  m = posix_openpt(O_RDWR | O_NOCTTY);
  grantpt(m);
  unlockpt(m);
  s = open(ptsname(m), O_RDWR | O_NOCTTY);
  struct winsize w = {30, 100, 0, 0};
  ioctl(m, TIOCSWINSZ, &w);
  struct termios before, after;
  tcgetattr(s, &before);

  pid_t p = start(v[1]);
  type("echo re''ady\r");
  check("a shell in the room", expect("ready", 8000));
  type("stty size; echo do''ne\r");
  check("the size", expect("done", 3000) && memmem(buf, have, "30 100", 6));
  w.ws_row = 41, w.ws_col = 123;
  ioctl(m, TIOCSWINSZ, &w);
  usleep(200000);
  type("stty size; echo do''ne\r");
  check("the size after a change", expect("done", 3000) && memmem(buf, have, "41 123", 6));
  type("tty; echo do''ne\r");
  check("it has a name", expect("done", 3000) && memmem(buf, have, "/dev/pts/", 9));
  type("sleep 50; echo rc=$?\r");
  usleep(500000);
  type("\x03");
  usleep(200000);
  type("echo st''ill\r");
  check("ctrl-c reaches the program, not the shell", expect("still", 3000));
  type("cat > /tmp/paste\r");
  usleep(300000);
  // 大きな貼りつけ: 部屋が読むのと、こちらが出すのを、止めずに
  {
    char line[64];
    fcntl(m, F_SETFL, O_NONBLOCK);
    for (int i = 0; i < 5000; i++) {
      int n = snprintf(line, sizeof line, "%05d 0123456789012345678901234567890123456789012\n", i);
      for (int at = 0; at < n;) {
        ssize_t r = write(m, line + at, n - at);
        if (r > 0)
          at += r;
        else {
          have = 0;
          expect("\x01none", 5);
        }
      }
    }
    fcntl(m, F_SETFL, 0);
  }
  type("\x04");
  usleep(300000);
  type("wc -c < /tmp/paste; echo do''ne\r");
  check("a big paste", expect("done", 10000) && memmem(buf, have, "250000", 6));
  // うしろに残ったものが、外の端末を読もうとする
  type("(sleep 2; head -c 1 < /dev/tty > /tmp/stolen; sleep 5) & exit 7\r");
  int st = ended(p, 5000);
  check("the exit status", WIFEXITED(st) && WEXITSTATUS(st) == 7);
  tcgetattr(s, &after);
  check("the terminal is as it was", before.c_iflag == after.c_iflag && before.c_oflag == after.c_oflag && before.c_lflag == after.c_lflag && !memcmp(before.c_cc, after.c_cc, 17));
  sleep(2);
  if (write(m, "zz\n", 3) < 0)
    perror("write");
  char b[8] = {0};
  struct pollfd q = {s, POLLIN, 0};
  check("keys after that stay outside", poll(&q, 1, 1000) == 1 && read(s, b, sizeof b) == 3 && !strcmp(b, "zz\n"));
  p = start(v[1]);
  type("wc -c < /tmp/stolen; echo do''ne\r");
  check("nothing was stolen", expect("done", 8000) && (memmem(buf, have, "\n0", 2) || memmem(buf, have, "such file", 9)));
  kill(p, SIGHUP);
  st = ended(p, 3000);
  check("the terminal goes away", st != -1);
  printf("roomtty: %d failed\n", fails);
  return fails != 0;
}
