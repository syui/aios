// キーボードやマウスの evdev (/dev/input/eventN) が Linux と同じか: virtio-input と USB の HID (PCI の xHCI)
//   evdev            装置ごとに、名前 (EVIOCGNAME)、id (EVIOCGID: bustype、vendor、product、version)、種類ごとのビット
//                    (EVIOCGBIT: 返るバイトの数と、立っている番号)、絶対の軸 (EVIOCGABS)。装置は名前の順に
//   evdev read SEC   SEC 秒のあいだ、みなの装置のイベントを読んで出す (時刻は出さず、1 つの SYN_REPORT までの
//                    まとまりが同じ時刻か、時刻が戻らないかだけ見る)。そのあいだに QEMU のモニタの sendkey や
//                    mouse_move、mouse_button で動かす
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

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IOLBF, 0);
  open_all();
  printf("devices: %d\n", ndev);
  if (argc > 2 && !strcmp(argv[1], "read")) {
    printf("reading for %s s\n", argv[2]);
    read_events(atoi(argv[2]));
  } else {
    for (int i = 0; i < ndev; i++)
      show(&devs[i]);
  }
  printf("bad: %d\n", bad);
  return bad;
}
