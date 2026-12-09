// キーボードやマウスの evdev (/dev/input/eventN) が Linux と同じか: virtio-input と USB の HID (PCI の xHCI)
//   evdev            装置ごとに、名前 (EVIOCGNAME)、id (EVIOCGID: bustype、vendor、product、version)、種類ごとのビット
//                    (EVIOCGBIT: 返るバイトの数と、立っている番号)、絶対の軸 (EVIOCGABS)。装置は名前の順に
//   evdev read SEC   SEC 秒のあいだ、みなの装置のイベントを読んで出す (時刻は出さず、1 つの SYN_REPORT までの
//                    まとまりが同じ時刻か、時刻が戻らないかだけ見る)。そのあいだに QEMU のモニタの sendkey や
//                    mouse_move、mouse_button で動かす
//   evdev clients    装置ごとに fd をいくつも開き (Linux の evdev_client)、fd に書いたイベント (evdev_write と
//                    input_inject_event) をどの fd も読むか: 1 つの SYN_REPORT までのまとまりで読めること、同じキーの
//                    押したままや 0 の REL は捨てること、EVIOCGRAB、EVIOCSCLOCKID (時計を変えると SYN_DROPPED)、
//                    あふれ (SYN_DROPPED と、いちばん新しいもの)、EVIOCREVOKE、開くまえのイベントは読まないこと
//   evdev ioctls     装置ごとに EVIOCGPHYS、EVIOCGUNIQ、EVIOCGPROP、EVIOCGKEY / LED / SND / SW (いまの様子と、その
//                    種類の溜まったイベントを捨てること)、EVIOCGREP / SREP、EVIOCGEFFECTS、EVIOCGMTSLOTS、EVIOCSABS、
//                    EVIOCGMASK / SMASK (fd ごとに種類や番号を読まない)、押したままのキーのくり返し
// 装置は QEMU の -device qemu-xhci -device usb-kbd -device usb-mouse -device usb-tablet (aios は AIOS_QEMU_ARGS と
// modprobe usbhid、Linux は test/linux-vm.sh rootexec と LINUX_QEMU_ARGS: ノードは root だけのもの)。1 行ずつ出す (aios と Linux で同じか、
// test/ldiff.sh でくらべる)。終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <time.h>
#include <unistd.h>

#define MAXDEV 32

static int bad;

struct dev {
  char name[256];
  char path[32];
  int fd;
};

static struct dev devs[MAXDEV];
static int ndev;

static int cmp(const void *a, const void *b) {
  int c = strcmp(((const struct dev *)a)->name, ((const struct dev *)b)->name);
  return c ? c : strcmp(((const struct dev *)a)->path, ((const struct dev *)b)->path);
}

static int count_nodes(void) {
  int n = 0;
  for (int i = 0; i < MAXDEV; i++) {
    char p[32];
    snprintf(p, sizeof p, "/dev/input/event%d", i);
    n += access(p, F_OK) == 0;
  }
  return n;
}

// Linux は USB の装置を起動のあとでうしろで数えるので、ノードの数が 1 秒変わらなくなるまで待つ (5 秒まで)
static void settle(void) {
  int last = -1, same = 0;
  for (int t = 0; t < 50 && same < 10; t++) {
    int n = count_nodes();
    same = n > 0 && n == last ? same + 1 : 0;
    last = n;
    usleep(100000);
  }
}

static void open_all(void) {
  settle();
  for (int i = 0; i < MAXDEV; i++) {
    char p[32];
    snprintf(p, sizeof p, "/dev/input/event%d", i);
    int fd = open(p, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    if (fd < 0)
      continue;
    struct dev *d = &devs[ndev++];
    d->fd = fd;
    snprintf(d->path, sizeof d->path, "%s", p);
    if (ioctl(fd, EVIOCGNAME(sizeof d->name), d->name) < 0)
      snprintf(d->name, sizeof d->name, "(%d)", -errno);
  }
  qsort(devs, ndev, sizeof devs[0], cmp);
}

static const char *type_name(int t) {
  switch (t) {
  case EV_SYN: return "SYN";
  case EV_KEY: return "KEY";
  case EV_REL: return "REL";
  case EV_ABS: return "ABS";
  case EV_MSC: return "MSC";
  case EV_SW: return "SW";
  case EV_LED: return "LED";
  case EV_SND: return "SND";
  case EV_REP: return "REP";
  case EV_FF: return "FF";
  }
  return "?";
}

// 立っているビットを「a-b」でまとめて
static void bits_line(const char *what, int ev, int fd) {
  unsigned char b[256];
  memset(b, 0, sizeof b);
  int n = ioctl(fd, EVIOCGBIT(ev, sizeof b), b);
  if (n < 0) {
    printf("  %s: (%d)\n", what, -errno);
    return;
  }
  char line[4096];
  int k = 0, first = -1;
  line[0] = 0;
  for (int i = 0; i <= n * 8; i++) {
    int on = i < n * 8 && (b[i / 8] >> (i % 8)) & 1;
    if (on && first < 0)
      first = i;
    if (!on && first >= 0) {
      if (k < (int)sizeof line - 32)
        k += snprintf(line + k, sizeof line - k, first == i - 1 ? " %d" : " %d-%d", first, i - 1);
      first = -1;
    }
  }
  printf("  %s: %d bytes:%s\n", what, n, line[0] ? line : " -");
}

static void show(struct dev *d) {
  int fd = d->fd;
  printf("%s\n", d->name);
  struct input_id id;
  if (ioctl(fd, EVIOCGID, &id) == 0)
    printf("  id: bus %#x vendor %#06x product %#06x version %#06x\n", id.bustype, id.vendor, id.product, id.version);
  else
    printf("  id: (%d)\n", -errno);
  int ver = 0;
  if (ioctl(fd, EVIOCGVERSION, &ver) == 0)
    printf("  version: %#x\n", ver);
  unsigned char ev[8] = {0};
  if (ioctl(fd, EVIOCGBIT(0, sizeof ev), ev) < 0) {
    printf("  ev: (%d)\n", -errno);
    bad++;
    return;
  }
  bits_line("ev", 0, fd);
  for (int t = 1; t < EV_CNT; t++) {
    if (!(ev[t / 8] >> (t % 8) & 1))
      continue;
    if (t == EV_REP) {
      printf("  REP\n");
      continue;
    }
    bits_line(type_name(t), t, fd);
    if (t == EV_ABS) {
      unsigned char ab[8] = {0};
      ioctl(fd, EVIOCGBIT(EV_ABS, sizeof ab), ab);
      for (int a = 0; a < ABS_CNT; a++) {
        if (!(ab[a / 8] >> (a % 8) & 1))
          continue;
        struct input_absinfo ai;
        if (ioctl(fd, EVIOCGABS(a), &ai) < 0) {
          printf("  abs %d: (%d)\n", a, -errno);
          bad++;
          continue;
        }
        printf("  abs %#x: min %d max %d fuzz %d flat %d resolution %d\n", a, ai.minimum, ai.maximum, ai.fuzz, ai.flat, ai.resolution);
      }
    }
  }
  // 種類 0 の大きさより小さい len は len だけ、ない種類は EINVAL
  unsigned char one[1];
  printf("  EVIOCGBIT(0, 1) = %d\n", ioctl(fd, EVIOCGBIT(0, 1), one));
  int r = ioctl(fd, EVIOCGBIT(0x1f, 8), ev);
  printf("  EVIOCGBIT(0x1f, 8) = %d%s\n", r, r < 0 && errno == EINVAL ? " EINVAL" : "");
}

static void read_events(int sec) {
  struct pollfd p[MAXDEV];
  for (int i = 0; i < ndev; i++)
    p[i] = (struct pollfd){.fd = devs[i].fd, .events = POLLIN};
  struct timespec end;
  clock_gettime(CLOCK_MONOTONIC, &end);
  end.tv_sec += sec;
  struct input_event last[MAXDEV];
  int open_pkt[MAXDEV] = {0};
  memset(last, 0, sizeof last);
  for (;;) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    long ms = (end.tv_sec - now.tv_sec) * 1000 + (end.tv_nsec - now.tv_nsec) / 1000000;
    if (ms <= 0)
      break;
    if (poll(p, ndev, ms) <= 0)
      continue;
    for (int i = 0; i < ndev; i++) {
      if (!(p[i].revents & POLLIN))
        continue;
      struct input_event e[64];
      long n = read(devs[i].fd, e, sizeof e);
      if (n < 0 || n % sizeof e[0]) {
        printf("%s: read %ld (%d)\n", devs[i].name, n, -errno);
        bad++;
        continue;
      }
      for (long k = 0; k < n / (long)sizeof e[0]; k++) {
        struct input_event *x = &e[k];
        long t = x->input_event_sec * 1000000L + x->input_event_usec;
        long lt = last[i].input_event_sec * 1000000L + last[i].input_event_usec;
        if (open_pkt[i] && t != lt) {
          printf("%s: time changed inside a packet\n", devs[i].name);
          bad++;
        }
        if (t < lt) {
          printf("%s: time went back\n", devs[i].name);
          bad++;
        }
        last[i] = *x;
        open_pkt[i] = !(x->type == EV_SYN && x->code == SYN_REPORT);
        printf("%s: %s %d %d\n", devs[i].name, type_name(x->type), x->code, x->value);
      }
      fflush(stdout);
    }
  }
}

// ---- evdev clients ----

static const char *ename(int e) {
  switch (e) {
  case EAGAIN: return "EAGAIN";
  case EBADF: return "EBADF";
  case EBUSY: return "EBUSY";
  case EINVAL: return "EINVAL";
  case ENODEV: return "ENODEV";
  case ENOTTY: return "ENOTTY";
  case EFAULT: return "EFAULT";
  }
  static char b[16];
  snprintf(b, sizeof b, "%d", e);
  return b;
}

// 答えか、エラーの名前
static void ret(const char *what, long r) {
  if (r < 0)
    printf("  %s = %s\n", what, ename(errno));
  else
    printf("  %s = %ld\n", what, r);
}

static int dev_open(const char *path) {
  int fd = open(path, O_RDWR | O_NONBLOCK | O_CLOEXEC);
  if (fd < 0) {
    printf("  open %s: %s\n", path, ename(errno));
    bad++;
  }
  return fd;
}

// 1 つ目のキー (KEY_POWER は aios の init が見るので使わない)
static int key_of(int fd) {
  unsigned char b[KEY_MAX / 8 + 1] = {0};
  int n = ioctl(fd, EVIOCGBIT(EV_KEY, sizeof b), b);
  for (int i = 1; i < n * 8; i++)
    if (i != KEY_POWER && (b[i / 8] >> (i % 8) & 1))
      return i;
  return -1;
}

static int has_bit(int fd, int ev, int code) {
  unsigned char b[KEY_MAX / 8 + 1] = {0};
  int n = ioctl(fd, EVIOCGBIT(ev, sizeof b), b);
  return code < n * 8 && (b[code / 8] >> (code % 8) & 1);
}

static struct input_event mk(int t, int c, int v) {
  struct input_event e;
  memset(&e, 0, sizeof e);
  e.type = t;
  e.code = c;
  e.value = v;
  return e;
}

// n このイベント (t, c, v の並び) を 1 度の write で
static long put(int fd, int n, const int *tcv) {
  struct input_event e[16];
  for (int i = 0; i < n; i++)
    e[i] = mk(tcv[i * 3], tcv[i * 3 + 1], tcv[i * 3 + 2]);
  return write(fd, e, n * sizeof e[0]);
}

static void put_packet(const char *who, int fd, int k, int v) {
  int ev[] = {EV_KEY, k, v, EV_SYN, SYN_REPORT, 0};
  ret(who, put(fd, 2, ev));
}

// 読めるだけ読んで出す (多いときは頭の 4 つと終わりの 4 つ)
static void drain(const char *who, int fd) {
  struct input_event e[512];
  long n = 0;
  for (;;) {
    long r = read(fd, e + n, (512 - n) * sizeof e[0]);
    if (r < 0 && n == 0) {
      printf("  %s: read %s\n", who, ename(errno));
      return;
    }
    if (r <= 0 || n + r / (long)sizeof e[0] >= 512)
      break;
    n += r / sizeof e[0];
  }
  printf("  %s: %ld events:", who, n);
  for (long i = 0; i < n; i++) {
    if (n > 8 && i == 4) {
      printf(" ...");
      i = n - 4;
    }
    printf(" %s/%d/%d", type_name(e[i].type), e[i].code, e[i].value);
  }
  printf("\n");
}

static void show_poll(const char *who, int fd) {
  struct pollfd p = {.fd = fd, .events = POLLIN | POLLOUT};
  int r = poll(&p, 1, 0);
  printf("  %s: poll %d%s%s%s%s\n", who, r, p.revents & POLLIN ? " IN" : "", p.revents & POLLOUT ? " OUT" : "",
         p.revents & POLLHUP ? " HUP" : "", p.revents & POLLERR ? " ERR" : "");
}

// fd のいちばん新しいイベントの時刻が clk の時計に近いか (5 秒より近ければ near)
static void near(const char *who, int fd, clockid_t clk) {
  struct input_event e[64];
  long r = read(fd, e, sizeof e);
  if (r < (long)sizeof e[0]) {
    printf("  %s: read %s\n", who, ename(errno));
    return;
  }
  struct timespec now;
  clock_gettime(clk, &now);
  long d = now.tv_sec - e[0].input_event_sec;
  printf("  %s: %s\n", who, d >= -5 && d <= 5 ? "near" : "far");
}

static void clients(struct dev *d) {
  printf("%s\n", d->name);
  int a = dev_open(d->path), b = dev_open(d->path);
  if (a < 0 || b < 0)
    return;
  int k = key_of(a);
  if (k < 0) {
    printf("  no key\n");
    close(a);
    close(b);
    return;
  }
  printf("  key %d\n", k);
  // 開いたばかりは何もない
  drain("a fresh", a);
  show_poll("a fresh", a);
  // どちらの fd も同じものを読む
  int pr[] = {EV_KEY, k, 1, EV_SYN, SYN_REPORT, 0, EV_KEY, k, 0, EV_SYN, SYN_REPORT, 0};
  ret("write a press+release", put(a, 4, pr));
  show_poll("a", a);
  drain("a", a);
  drain("b", b);
  // 大きさ: 0 はなにもしない、1 つより小さいと EINVAL、余りは捨てる
  struct input_event e2[2] = {mk(EV_KEY, k, 1), mk(EV_SYN, SYN_REPORT, 0)};
  ret("write 0", write(a, e2, 0));
  ret("write 10", write(a, e2, 10));
  ret("write 30 (press)", write(a, e2, 30));
  drain("a before SYN", a);
  show_poll("a before SYN", a);
  ret("write SYN", write(a, &e2[1], sizeof e2[1]));
  drain("a", a);
  drain("b", b);
  // 押したままをもう一度は捨てる (SYN_REPORT だけも出ない)
  put_packet("write press again", a, k, 1);
  drain("a", a);
  put_packet("write release", a, k, 0);
  drain("a", a);
  drain("b", b);
  // ないキー、ない種類、0 の REL
  int nk[] = {EV_KEY, KEY_MAX, 1, EV_SYN, SYN_REPORT, 0};
  ret("write KEY_MAX", put(a, 2, nk));
  int na[] = {EV_ABS, ABS_MISC, 1, EV_SYN, SYN_REPORT, 0};
  ret("write ABS_MISC", put(a, 2, na));
  drain("a", a);
  if (has_bit(a, EV_REL, REL_X)) {
    int r0[] = {EV_REL, REL_X, 0, EV_SYN, SYN_REPORT, 0};
    ret("write REL_X 0", put(a, 2, r0));
    drain("a", a);
    int r5[] = {EV_REL, REL_X, 5, EV_SYN, SYN_REPORT, 0};
    ret("write REL_X 5", put(a, 2, r5));
    drain("a", a);
  }
  if (has_bit(a, EV_ABS, ABS_X)) {
    // まず 50 にしておく (前の値によらないように: 読んで捨てる)
    int a0[] = {EV_ABS, ABS_X, 50, EV_SYN, SYN_REPORT, 0};
    struct input_event junk[64];
    put(a, 2, a0);
    while (read(a, junk, sizeof junk) > 0 || read(b, junk, sizeof junk) > 0)
      ;
    int a1[] = {EV_ABS, ABS_X, 100, EV_SYN, SYN_REPORT, 0};
    ret("write ABS_X 100", put(a, 2, a1));
    drain("a", a);
    ret("write ABS_X 100 again", put(a, 2, a1));
    drain("a", a);
  }
  if (has_bit(a, EV_MSC, MSC_SCAN)) {
    int ms[] = {EV_MSC, MSC_SCAN, 0x70004, EV_SYN, SYN_REPORT, 0};
    ret("write MSC_SCAN", put(a, 2, ms));
    drain("a", a);
  }
  // read の大きさ
  char tiny[16];
  ret("read a 0 (empty)", read(a, tiny, 0));
  ret("read a 10", read(a, tiny, 10));
  put_packet("write press", a, k, 1);
  ret("read a 0", read(a, tiny, 0));
  put_packet("write release", a, k, 0);
  drain("a", a);
  drain("b", b);

  // EVIOCGRAB: つかんだ fd だけが読む。2 度目やほかの fd は EBUSY、つかんでいない fd が放すと EINVAL
  ret("grab a", ioctl(a, EVIOCGRAB, (void *)1));
  ret("grab b", ioctl(b, EVIOCGRAB, (void *)1));
  ret("grab a again", ioctl(a, EVIOCGRAB, (void *)1));
  ret("write b press+release", put(b, 4, pr));
  drain("a", a);
  drain("b", b);
  ret("ungrab b", ioctl(b, EVIOCGRAB, (void *)0));
  ret("ungrab a", ioctl(a, EVIOCGRAB, (void *)0));
  ret("ungrab a again", ioctl(a, EVIOCGRAB, (void *)0));
  ret("write b press+release", put(b, 4, pr));
  drain("a", a);
  drain("b", b);
  // 閉じると放す
  int c = dev_open(d->path);
  ret("grab c", ioctl(c, EVIOCGRAB, (void *)1));
  close(c);
  ret("grab a after close c", ioctl(a, EVIOCGRAB, (void *)1));
  ret("ungrab a", ioctl(a, EVIOCGRAB, (void *)0));

  // EVIOCSCLOCKID: 時刻の時計 (既定は壁の時計)
  int clk = 99;
  ret("clock a 99", ioctl(a, EVIOCSCLOCKID, &clk));
  clk = CLOCK_MONOTONIC;
  ret("clock a MONOTONIC", ioctl(a, EVIOCSCLOCKID, &clk));
  c = dev_open(d->path);
  clk = CLOCK_BOOTTIME;
  ret("clock c BOOTTIME", ioctl(c, EVIOCSCLOCKID, &clk));
  ret("write a press+release", put(a, 4, pr));
  near("a mono", a, CLOCK_MONOTONIC);
  near("b real", b, CLOCK_REALTIME);
  near("c boot", c, CLOCK_BOOTTIME);
  close(c);
  // 溜まっているときに時計を変えると、捨てて SYN_DROPPED (つぎの SYN_REPORT まで読めない)
  put_packet("write press", a, k, 1);
  clk = CLOCK_REALTIME;
  ret("clock a REALTIME", ioctl(a, EVIOCSCLOCKID, &clk));
  drain("a", a);
  show_poll("a", a);
  put_packet("write release", a, k, 0);
  drain("a", a);
  drain("b", b);
  // 同じ時計なら捨てない
  ret("write a press+release", put(a, 4, pr));
  ret("clock a REALTIME again", ioctl(a, EVIOCSCLOCKID, &clk));
  drain("a", a);
  drain("b", b);

  // あふれ: 古いものを捨てて SYN_DROPPED と、いちばん新しいもの
  struct input_event many[160];
  for (int i = 0; i < 40; i++) {
    many[i * 4] = mk(EV_KEY, k, 1);
    many[i * 4 + 1] = mk(EV_SYN, SYN_REPORT, 0);
    many[i * 4 + 2] = mk(EV_KEY, k, 0);
    many[i * 4 + 3] = mk(EV_SYN, SYN_REPORT, 0);
  }
  ret("write 40 packets", write(a, many, sizeof many));
  drain("a", a);
  drain("b", b);
  ret("write 9 packets", write(a, many, 36 * sizeof many[0]));
  drain("a", a);

  // 開くまえのイベントは読まない
  put_packet("write press", a, k, 1);
  c = dev_open(d->path);
  drain("c opened after", c);
  put_packet("write release", a, k, 0);
  drain("c", c);
  close(c);
  drain("a", a);
  drain("b", b);

  // EVIOCREVOKE: そのあと読む、書く、ioctl は ENODEV、poll は HUP と ERR。つかんでいれば放す
  ret("revoke b 1", ioctl(b, EVIOCREVOKE, (void *)1));
  ret("revoke b", ioctl(b, EVIOCREVOKE, (void *)0));
  ret("write a press+release", put(a, 4, pr));
  drain("a", a);
  drain("b", b);
  show_poll("b", b);
  ret("write b", put(b, 4, pr));
  int ver;
  ret("version b", ioctl(b, EVIOCGVERSION, &ver));
  ret("revoke b again", ioctl(b, EVIOCREVOKE, (void *)0));
  drain("a", a);
  c = dev_open(d->path);
  ret("grab c", ioctl(c, EVIOCGRAB, (void *)1));
  ret("revoke c", ioctl(c, EVIOCREVOKE, (void *)0));
  ret("grab a after revoke c", ioctl(a, EVIOCGRAB, (void *)1));
  ret("ungrab a", ioctl(a, EVIOCGRAB, (void *)0));
  close(c);

  // 知らない ioctl は EINVAL (端末のものも)、GRAB の大きさがちがうものも
  struct termios_like {
    char b[64];
  } t;
  ret("TCGETS", ioctl(a, 0x5401, &t));
  ret("GRAB size 1", ioctl(a, _IOW('E', 0x90, char), (void *)1));
  close(a);
  close(b);
}

// ---- evdev ioctls ----

// 文字の答え (EVIOCGPHYS、EVIOCGUNIQ): 長さと、NUL までの中身
static void str_ioctl(const char *what, int fd, unsigned long req, int len) {
  char b[256];
  memset(b, 'x', sizeof b);
  int r = ioctl(fd, req, b);
  if (r < 0) {
    printf("  %s = %s\n", what, ename(errno));
    return;
  }
  printf("  %s = %d \"%.*s\"%s\n", what, r, (int)strnlen(b, r), b, r > 0 && b[r - 1] ? " (no NUL)" : "");
}

// ビットの答え: 長さと、立っている番号
static void bits_ioctl(const char *what, int fd, unsigned long req) {
  unsigned char b[256];
  memset(b, 0, sizeof b);
  int r = ioctl(fd, req, b);
  if (r < 0) {
    printf("  %s = %s\n", what, ename(errno));
    return;
  }
  printf("  %s = %d:", what, r);
  int any = 0;
  for (int i = 0; i < r * 8; i++)
    if (b[i / 8] >> (i % 8) & 1) {
      printf(" %d", i);
      any = 1;
    }
  printf("%s\n", any ? "" : " -");
}

struct mask {
  unsigned int type, codes_size;
  unsigned long long codes_ptr;
};

static void get_mask(const char *what, int fd, int type, int size) {
  unsigned char b[128];
  memset(b, 0xaa, sizeof b);
  struct mask m = {type, size, (unsigned long long)(unsigned long)b};
  int r = ioctl(fd, EVIOCGMASK, &m);
  if (r < 0) {
    printf("  %s = %s\n", what, ename(errno));
    return;
  }
  printf("  %s = %d:", what, r);
  for (int i = 0; i < size && i < 16; i++)
    printf(" %02x", b[i]);
  printf("\n");
}

static void set_mask(const char *what, int fd, int type, const unsigned char *codes, int size) {
  struct mask m = {type, size, (unsigned long long)(unsigned long)codes};
  ret(what, ioctl(fd, EVIOCSMASK, &m));
}

static void ioctls(struct dev *d) {
  printf("%s\n", d->name);
  int a = dev_open(d->path), b = dev_open(d->path);
  if (a < 0 || b < 0)
    return;
  str_ioctl("phys", a, EVIOCGPHYS(256), 256);
  str_ioctl("phys 4", a, EVIOCGPHYS(4), 4);
  str_ioctl("uniq", a, EVIOCGUNIQ(256), 256);
  bits_ioctl("prop", a, EVIOCGPROP(256));
  bits_ioctl("prop 1", a, EVIOCGPROP(1));
  bits_ioctl("key", a, EVIOCGKEY(256));
  bits_ioctl("key 2", a, EVIOCGKEY(2));
  bits_ioctl("led", a, EVIOCGLED(256));
  bits_ioctl("snd", a, EVIOCGSND(256));
  bits_ioctl("sw", a, EVIOCGSW(256));
  int eff = -1;
  ret("effects", ioctl(a, EVIOCGEFFECTS, &eff));
  printf("  effects: %d\n", eff);
  int slots[4] = {ABS_MT_SLOT};
  ret("mtslots", ioctl(a, EVIOCGMTSLOTS(sizeof slots), slots));
  unsigned int rep[2] = {7, 7};
  ret("getrep", ioctl(a, EVIOCGREP, rep));
  printf("  rep: %u %u\n", rep[0], rep[1]);
  int k = key_of(a);
  if (k < 0) {
    printf("  no key\n");
    close(a);
    close(b);
    return;
  }
  printf("  key %d\n", k);
  // 押したままを EVIOCGKEY で見て、その fd に溜まった KEY を捨てる (ほかの種類と、ほかの fd は残る)
  int msc = has_bit(a, EV_MSC, MSC_SCAN);
  int pk[] = {EV_MSC, MSC_SCAN, 0x70004, EV_KEY, k, 1, EV_SYN, SYN_REPORT, 0};
  ret("write press", msc ? put(a, 3, pk) : put(a, 2, pk + 3));
  bits_ioctl("key", a, EVIOCGKEY(256));
  drain("a", a);
  drain("b", b);
  int rk[] = {EV_KEY, k, 0, EV_SYN, SYN_REPORT, 0};
  ret("write release", put(a, 2, rk));
  bits_ioctl("key", a, EVIOCGKEY(256));
  drain("a", a);
  drain("b", b);
  // EVIOCSREP: EV_REP のイベントになって、つぎの SYN_REPORT といっしょに読める
  unsigned int nrep[2] = {500, 50};
  ret("setrep 500 50", ioctl(a, EVIOCSREP, nrep));
  ret("getrep", ioctl(a, EVIOCGREP, rep));
  printf("  rep: %u %u\n", rep[0], rep[1]);
  drain("a", a);
  int pr[] = {EV_KEY, k, 1, EV_SYN, SYN_REPORT, 0, EV_KEY, k, 0, EV_SYN, SYN_REPORT, 0};
  ret("write press+release", put(a, 4, pr));
  drain("a", a);
  nrep[0] = 250;
  nrep[1] = 33;
  ret("setrep 250 33", ioctl(a, EVIOCSREP, nrep));
  ret("write press+release", put(a, 4, pr));
  drain("a", a);
  drain("b", b);
  // ソフトのキーのくり返し (EV_REP のある装置): 押したまま 400 ms で value 2、その SYN_REPORT は value 1。放せば止まる
  if (has_bit(a, 0, EV_REP)) {
    put(a, 2, pr);
    usleep(400000);
    put(a, 2, pr + 6);
    struct input_event e[256];
    long n = read(a, e, sizeof e);
    n = n < 0 ? 0 : n / sizeof e[0];
    int reps = 0, ok = n >= 4;
    for (long i = 2; i + 2 < n; i += 2) {
      ok &= e[i].type == EV_KEY && e[i].code == k && e[i].value == 2 && e[i + 1].type == EV_SYN && e[i + 1].value == 1;
      reps++;
    }
    printf("  repeat: %s %s/%d/%d %s/%d/%d ... %s/%d/%d %s/%d/%d\n", reps > 0 && ok ? "ok" : "bad", type_name(e[0].type), e[0].code,
           e[0].value, type_name(e[2].type), e[2].code, e[2].value, type_name(e[n - 2].type), e[n - 2].code, e[n - 2].value,
           type_name(e[n - 1].type), e[n - 1].code, e[n - 1].value);
    usleep(300000);
    drain("a after release", a);
    while (read(b, e, sizeof e) > 0)
      ;
  }
  // LED: EVIOCGLED で見えて、溜まった LED は捨てる
  if (has_bit(a, EV_LED, LED_CAPSL)) {
    int l1[] = {EV_LED, LED_CAPSL, 1, EV_SYN, SYN_REPORT, 0};
    ret("write led on", put(a, 2, l1));
    bits_ioctl("led", a, EVIOCGLED(256));
    drain("a", a);
    drain("b", b);
    int l0[] = {EV_LED, LED_CAPSL, 0, EV_SYN, SYN_REPORT, 0};
    ret("write led off", put(a, 2, l0));
    bits_ioctl("led", b, EVIOCGLED(256));
    drain("a", a);
    drain("b", b);
  }
  // EVIOCSABS: 軸の決まりをかえる (なければ EINVAL)
  struct input_absinfo ai, old;
  ret("getabs x", ioctl(a, EVIOCGABS(ABS_X), &old));
  ai = old;
  ai.minimum = 3;
  ai.maximum = 999;
  ai.fuzz = 0;
  ai.resolution = 5;
  ret("setabs x", ioctl(a, EVIOCSABS(ABS_X), &ai));
  memset(&ai, 0, sizeof ai);
  if (ioctl(b, EVIOCGABS(ABS_X), &ai) == 0)
    printf("  abs x: min %d max %d res %d\n", ai.minimum, ai.maximum, ai.resolution);
  ret("setabs x back", ioctl(a, EVIOCSABS(ABS_X), &old));
  ret("setabs mt_slot", ioctl(a, EVIOCSABS(ABS_MT_SLOT), &old));
  // EVIOCGMASK / EVIOCSMASK
  get_mask("getmask 0", a, 0, 8);
  get_mask("getmask key", a, EV_KEY, 8);
  get_mask("getmask 99", a, 99, 8);
  unsigned char m0[8] = {0};
  m0[0] = 1 << EV_SYN | 1 << EV_KEY;
  set_mask("setmask 0 (SYN KEY)", a, 0, m0, sizeof m0);
  get_mask("getmask 0", a, 0, 8);
  if (msc) {
    ret("write msc+press", put(a, 3, pk));
    drain("a", a);
    drain("b", b);
    ret("write release", put(a, 2, rk));
    drain("a", a);
    drain("b", b);
  }
  unsigned char mk_[96] = {0};
  set_mask("setmask key (none)", a, EV_KEY, mk_, sizeof mk_);
  get_mask("getmask key", a, EV_KEY, 8);
  ret("write press+release", put(a, 4, pr));
  drain("a", a);
  drain("b", b);
  set_mask("setmask 99", a, 99, mk_, sizeof mk_);
  memset(mk_, 0xff, sizeof mk_);
  set_mask("setmask key (all)", a, EV_KEY, mk_, sizeof mk_);
  set_mask("setmask 0 (all)", a, 0, mk_, 8);
  ret("write press+release", put(a, 4, pr));
  drain("a", a);
  struct mask bad_ = {EV_KEY, 8, 1};
  ret("setmask bad ptr", ioctl(a, EVIOCSMASK, &bad_));
  close(a);
  close(b);
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IOLBF, 0);
  open_all();
  printf("devices: %d\n", ndev);
  if (argc > 1 && !strcmp(argv[1], "ioctls")) {
    for (int i = 0; i < ndev; i++)
      ioctls(&devs[i]);
  } else if (argc > 1 && !strcmp(argv[1], "clients")) {
    for (int i = 0; i < ndev; i++)
      clients(&devs[i]);
  } else if (argc > 2 && !strcmp(argv[1], "read")) {
    printf("reading for %s s\n", argv[2]);
    read_events(atoi(argv[2]));
  } else {
    for (int i = 0; i < ndev; i++)
      show(&devs[i]);
  }
  printf("bad: %d\n", bad);
  return bad;
}
