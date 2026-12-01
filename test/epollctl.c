// epoll_ctl の決まり (Linux の do_epoll_ctl): EPOLLEXCLUSIVE と、epoll の入れ子:
//   - EPOLL_CTL_MOD に EPOLLEXCLUSIVE は EINVAL。EPOLLEXCLUSIVE で入れたものの MOD も EINVAL (印をつけなくても)
//   - EPOLLEXCLUSIVE といっしょに使えるのは EPOLLIN、EPOLLOUT、EPOLLERR、EPOLLHUP、EPOLLWAKEUP、EPOLLET だけ (ほかは EINVAL)
//   - epoll の fd を EPOLLEXCLUSIVE で入れるのは EINVAL (入れ子の exclusive はない)
//   - 起こすのは「1 つ以上」(Linux の決まり): ここでは起きたかどうかだけ (数は aios とちがってよい)
//   - 自分を入れるのは EINVAL、輪になるもの (2 つ、3 つ) と、上と下あわせて 4 段 (EP_MAX_NESTS) をこえる入れ子は ELOOP。
//     輪をこころみたあとも、待つ・見るのはふつうに (aios は前は 2 つの輪を入れられて、待つと止まった)
// 出すだけのテスト: test/ldiff.sh epollctl で Linux とくらべる
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/socket.h>
#include <unistd.h>

#ifndef EPOLLEXCLUSIVE
#define EPOLLEXCLUSIVE (1u << 28)
#endif

static const char *en(int r) {
  if (r >= 0)
    return "ok";
  switch (errno) {
  case EINVAL: return "EINVAL";
  case EEXIST: return "EEXIST";
  case ENOENT: return "ENOENT";
  case EPERM: return "EPERM";
  case ELOOP: return "ELOOP";
  case EBADF: return "EBADF";
  default: return strerror(errno);
  }
}

static int ctl(const char *what, int ep, int op, int fd, unsigned ev) {
  struct epoll_event e = {.events = ev, .data.u64 = 7};
  int r = epoll_ctl(ep, op, fd, &e);
  printf("%-50s %s\n", what, en(r));
  return r;
}

// いま知らせるもの (待たない)
static void ready(const char *what, int ep) {
  struct epoll_event e[4];
  int n = epoll_wait(ep, e, 4, 0);
  printf("%-50s %d", what, n);
  for (int i = 0; i < n; i++)
    printf(" 0x%x", e[i].events);
  putchar('\n');
}

static volatile int woke[4];
static int eps[4];
static void *waiter2(void *a) {
  int i = (int)(long)a;
  struct epoll_event e;
  if (epoll_wait(eps[i], &e, 1, 2000) > 0)
    woke[i] = 1;
  return 0;
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  int p[2];
  pipe(p);
  int ep = epoll_create1(0);

  puts("== add / mod / del");
  ctl("add IN|EXCLUSIVE", ep, EPOLL_CTL_ADD, p[0], EPOLLIN | EPOLLEXCLUSIVE);
  ctl("add again", ep, EPOLL_CTL_ADD, p[0], EPOLLIN | EPOLLEXCLUSIVE);
  ctl("mod IN (item is exclusive)", ep, EPOLL_CTL_MOD, p[0], EPOLLIN);
  ctl("mod IN|EXCLUSIVE", ep, EPOLL_CTL_MOD, p[0], EPOLLIN | EPOLLEXCLUSIVE);
  write(p[1], "x", 1);
  ready("ready (exclusive item)", ep);
  char c;
  read(p[0], &c, 1);
  ctl("del", ep, EPOLL_CTL_DEL, p[0], 0);
  ctl("add IN", ep, EPOLL_CTL_ADD, p[0], EPOLLIN);
  ctl("mod IN|EXCLUSIVE (plain item)", ep, EPOLL_CTL_MOD, p[0], EPOLLIN | EPOLLEXCLUSIVE);
  ctl("mod IN|OUT", ep, EPOLL_CTL_MOD, p[0], EPOLLIN | EPOLLOUT);
  ctl("del", ep, EPOLL_CTL_DEL, p[0], 0);
  ctl("mod (not there) IN|EXCLUSIVE", ep, EPOLL_CTL_MOD, p[0], EPOLLIN | EPOLLEXCLUSIVE);
  ctl("del (not there)", ep, EPOLL_CTL_DEL, p[0], 0);
  // DEL の events は見ない
  ctl("add IN", ep, EPOLL_CTL_ADD, p[0], EPOLLIN);
  ctl("del with EXCLUSIVE|ONESHOT in events", ep, EPOLL_CTL_DEL, p[0], EPOLLEXCLUSIVE | EPOLLONESHOT);

  puts("== flags with EXCLUSIVE");
  static const struct {
    const char *n;
    unsigned v;
  } fl[] = {
      {"OUT", EPOLLOUT}, {"ET", EPOLLET}, {"ERR", EPOLLERR}, {"HUP", EPOLLHUP}, {"WAKEUP", EPOLLWAKEUP},
      {"IN|OUT|ET", EPOLLIN | EPOLLOUT | EPOLLET}, {"PRI", EPOLLPRI}, {"RDHUP", EPOLLRDHUP}, {"ONESHOT", EPOLLONESHOT},
      {"RDNORM", EPOLLRDNORM}, {"RDBAND", EPOLLRDBAND}, {"WRNORM", EPOLLWRNORM}, {"WRBAND", EPOLLWRBAND},
      {"MSG", EPOLLMSG}, {"none", 0}, {"bit 20", 1u << 20},
  };
  for (size_t i = 0; i < sizeof fl / sizeof *fl; i++) {
    char w[64];
    snprintf(w, sizeof w, "add EXCLUSIVE|%s", fl[i].n);
    if (ctl(w, ep, EPOLL_CTL_ADD, p[0], EPOLLEXCLUSIVE | fl[i].v) == 0)
      epoll_ctl(ep, EPOLL_CTL_DEL, p[0], 0);
  }

  puts("== epoll in epoll");
  int ep2 = epoll_create1(0);
  ctl("add epoll IN|EXCLUSIVE", ep, EPOLL_CTL_ADD, ep2, EPOLLIN | EPOLLEXCLUSIVE);
  ctl("add epoll IN", ep, EPOLL_CTL_ADD, ep2, EPOLLIN);
  ctl("add itself IN", ep, EPOLL_CTL_ADD, ep, EPOLLIN);
  ctl("add itself IN|EXCLUSIVE", ep, EPOLL_CTL_ADD, ep, EPOLLIN | EPOLLEXCLUSIVE);
  ctl("add epoll into the inner IN", ep2, EPOLL_CTL_ADD, ep, EPOLLIN);
  int ev = eventfd(0, 0);
  ctl("add eventfd IN|EXCLUSIVE", ep, EPOLL_CTL_ADD, ev, EPOLLIN | EPOLLEXCLUSIVE);
  ctl("add regular file? (/dev/null) IN|EXCLUSIVE", ep, EPOLL_CTL_ADD, open("/dev/null", 0), EPOLLIN | EPOLLEXCLUSIVE);
  ctl("bad epfd (a pipe) IN|EXCLUSIVE", p[0], EPOLL_CTL_ADD, ev, EPOLLIN | EPOLLEXCLUSIVE);

  puts("== wake");
  // 4 つの epoll が同じパイプを EXCLUSIVE で見て、4 つのスレッドがそれぞれで待つ: 1 バイト書くと、1 つ以上が起きる
  int q[2];
  pipe(q);
  for (int i = 0; i < 4; i++) {
    eps[i] = epoll_create1(0);
    struct epoll_event e = {.events = EPOLLIN | EPOLLEXCLUSIVE};
    epoll_ctl(eps[i], EPOLL_CTL_ADD, q[0], &e);
  }
  pthread_t t[4];
  for (int i = 0; i < 4; i++)
    pthread_create(&t[i], 0, waiter2, (void *)(long)i);
  usleep(200000);
  write(q[1], "x", 1);
  for (int i = 0; i < 4; i++)
    pthread_join(t[i], 0);
  int n = 0;
  for (int i = 0; i < 4; i++)
    n += woke[i];
  printf("%-50s %s\n", "exclusive: at least one woke", n >= 1 ? "yes" : "no");

  puts("== nest");
  {
    // 輪: a に b、b に a / a に b、b に c、c に a
    int a = epoll_create1(0), b = epoll_create1(0), c3 = epoll_create1(0);
    ctl("a <- b", a, EPOLL_CTL_ADD, b, EPOLLIN);
    ctl("b <- a (loop of 2)", b, EPOLL_CTL_ADD, a, EPOLLIN);
    ctl("b <- c", b, EPOLL_CTL_ADD, c3, EPOLLIN);
    ctl("c <- a (loop of 3)", c3, EPOLL_CTL_ADD, a, EPOLLIN);
    ctl("c <- b (loop of 2, below)", c3, EPOLL_CTL_ADD, b, EPOLLIN);
    ready("ready a (nothing)", a);
    // 中のものが読めるようになると、上の epoll も読める
    int e2 = eventfd(1, 0);
    ctl("c <- eventfd (readable)", c3, EPOLL_CTL_ADD, e2, EPOLLIN);
    ready("ready c", c3);
    ready("ready b", b);
    ready("ready a", a);
    // DEL すると、入れなおせる (輪でなくなる): b から c を外せば、c に b を入れられる
    ctl("b: del c", b, EPOLL_CTL_DEL, c3, 0);
    ctl("c <- b (no loop now)", c3, EPOLL_CTL_ADD, b, EPOLLIN);
    ctl("b <- c (loop again)", b, EPOLL_CTL_ADD, c3, EPOLLIN);
    close(a);
    close(b);
    close(c3);
    close(e2);
  }
  {
    // 上から順に: x0 <- x1 <- x2 ... (入れる先の上にいくつあるか)
    int x[7];
    for (int i = 0; i < 7; i++)
      x[i] = epoll_create1(0);
    for (int i = 0; i + 1 < 7; i++) {
      char w[64];
      snprintf(w, sizeof w, "top-down: x%d <- x%d", i, i + 1);
      ctl(w, x[i], EPOLL_CTL_ADD, x[i + 1], EPOLLIN);
    }
    for (int i = 0; i < 7; i++)
      close(x[i]);
    // 下から順に: y5 <- y6、y4 <- y5 ... (入れるものの下にいくつあるか)
    int y[7];
    for (int i = 0; i < 7; i++)
      y[i] = epoll_create1(0);
    for (int i = 5; i >= 0; i--) {
      char w[64];
      snprintf(w, sizeof w, "bottom-up: y%d <- y%d", i, i + 1);
      ctl(w, y[i], EPOLL_CTL_ADD, y[i + 1], EPOLLIN);
    }
    // 上が外れれば (閉じれば) 足せる
    close(y[1]);
    ctl("after closing y1: y0 <- y2", y[0], EPOLL_CTL_ADD, y[2], EPOLLIN);
    for (int i = 0; i < 7; i++)
      if (i != 1)
        close(y[i]);
    // 両方から: 上に 2、下に 2 の 2 つをつなぐ
    int u[3], d[3];
    for (int i = 0; i < 3; i++) {
      u[i] = epoll_create1(0);
      d[i] = epoll_create1(0);
    }
    ctl("u0 <- u1", u[0], EPOLL_CTL_ADD, u[1], EPOLLIN);
    ctl("u1 <- u2", u[1], EPOLL_CTL_ADD, u[2], EPOLLIN);
    ctl("d0 <- d1", d[0], EPOLL_CTL_ADD, d[1], EPOLLIN);
    ctl("d1 <- d2", d[1], EPOLL_CTL_ADD, d[2], EPOLLIN);
    ctl("u2 <- d0 (2 above, 2 below)", u[2], EPOLL_CTL_ADD, d[0], EPOLLIN);
    ctl("u1 <- d1 (1 above, 1 below)", u[1], EPOLL_CTL_ADD, d[1], EPOLLIN);
    ctl("u2 <- d1 (2 above, 1 below)", u[2], EPOLL_CTL_ADD, d[1], EPOLLIN);
    ctl("u2 <- d2 (2 above, 0 below)", u[2], EPOLL_CTL_ADD, d[2], EPOLLIN);
  }
  return 0;
}
