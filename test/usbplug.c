// USB の装置をつないだり外したり (QEMU のモニタの device_add と device_del) したときに、/sys と /dev が Linux と同じに
// 変わるか (Linux の drivers/usb/core/hub.c の hub_port_connect_change と usb_disconnect、input の evdev_disconnect、usbfs
// の usbdev_remove)
//   usbplug STEPS    はじめのようすを出し、STEPS 回、変わるのを待って (変わって 1.5 秒そのままになるまで。60 秒まで)
//                    変わったあとのようすを出す。ようすは /sys/bus/usb/devices (devnum、product、ドライバ、場所)、
//                    /dev/bus/usb (ルートハブのポートの GetPortStatus も)、/sys/class/input (name と eventN)、
//                    /dev/input、/sys/bus/hid/devices と /sys/dev/char の 189:N と 13:N のリンク。開いておいた
//                    /dev/input/eventN と /dev/bus/usb/BBB/DDD の fd を、変わるたびに読み、poll し、ioctl する (外した
//                    装置は ENODEV、POLLHUP と POLLERR)。ドライバのない口の bulk の IN (usb-ccid) には転送を出しておき、
//                    REAPURBNDELAY で見る (外すと ESHUTDOWN で終わる: Linux の usb_hcd_flush_endpoint)
// USB のストレージ: /dev/sdX と /proc/partitions、/sys/block、/sys/bus/scsi/devices、/sys/class の scsi_host と
// scsi_disk。/dev/sdX の fd も開いておき (pread、BLKGETSIZE64)、外れたものは 2 度目に見たときに閉じる
// 待つ前に「usbplug: ready N」を /dev/kmsg (シリアル) と /tmp/usbplug-ready に書く。test/usbplug.py がそれを見てモニタに
// コマンドを送る
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/fs.h>
#include <linux/input.h>
#include <linux/usbdevice_fs.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>

static int cmp(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

static int names(const char *dir, char **out, int max) {
  DIR *d = opendir(dir);
  if (!d)
    return -1;
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < max)
    if (strcmp(e->d_name, ".") && strcmp(e->d_name, ".."))
      out[n++] = strdup(e->d_name);
  closedir(d);
  qsort(out, n, sizeof(char *), cmp);
  return n;
}

static char snap[65536];
static size_t at;

static void put(const char *f, ...) __attribute__((format(printf, 1, 2)));
static void put(const char *f, ...) {
  __builtin_va_list ap;
  __builtin_va_start(ap, f);
  int n = vsnprintf(snap + at, sizeof snap - at, f, ap);
  __builtin_va_end(ap);
  if (n > 0)
    at = at + n < sizeof snap ? at + n : sizeof snap - 1;
}

// ファイルの中身 (1 行目、改行なし)。なければ -
static void line(const char *dir, const char *f, char *out, size_t n) {
  char p[PATH_MAX];
  snprintf(p, sizeof p, "%s/%s", dir, f);
  int fd = open(p, O_RDONLY);
  ssize_t k = fd < 0 ? -1 : read(fd, out, n - 1);
  if (fd >= 0)
    close(fd);
  if (k < 0) {
    strcpy(out, "-");
    k = 1;
  }
  out[k] = 0;
  char *e = strchr(out, '\n');
  if (e)
    *e = 0;
}

// リンクの終わりの名前 (なければ -)
static void base(const char *dir, const char *l, char *out, size_t n) {
  char p[PATH_MAX], t[PATH_MAX] = {0};
  snprintf(p, sizeof p, "%s/%s", dir, l);
  if (readlink(p, t, sizeof t - 1) < 0) {
    snprintf(out, n, "-");
    return;
  }
  char *s = strrchr(t, '/');
  snprintf(out, n, "%s", s ? s + 1 : t);
}

static void list(const char *title, const char *dir, int sysdev) {
  char *n[256];
  int k = names(dir, n, 256);
  put("%s:", title);
  if (k < 0)
    put(" %s", strerror(errno));
  put("\n");
  for (int i = 0; i < k; i++) {
    char p[PATH_MAX], real[PATH_MAX], a[256], b[256], c[256], d[256];
    snprintf(p, sizeof p, "%s/%s", dir, n[i]);
    if (!sysdev) {
      put("  %s\n", n[i]);
    } else if (!realpath(p, real)) {
      put("  %s: %s\n", n[i], strerror(errno));
    } else if (sysdev == 1) {
      // /sys/bus/usb/devices: 装置は devnum と product、口はドライバ。場所は /sys/devices から
      base(real, "driver", d, sizeof d);
      if (strchr(n[i], ':'))
        put("  %s driver %s\n", n[i], d);
      else {
        line(real, "busnum", a, sizeof a);
        line(real, "devnum", b, sizeof b);
        line(real, "product", c, sizeof c);
        put("  %s %s/%s \"%s\" driver %s at %s\n", n[i], a, b, c, d, strstr(real, "/usb") ? strstr(real, "/usb") + 1 : real);
      }
    } else if (sysdev == 2) {
      // /sys/class/input: name と dev、上 (inputN か HID の装置)
      line(real, "name", a, sizeof a);
      line(real, "dev", b, sizeof b);
      char *s = strrchr(real, '/');
      *s = 0;
      s = strrchr(real, '/');
      put("  %s \"%s\" dev %s under %s\n", n[i], a, b, s ? s + 1 : real);
    } else {
      // /sys/bus/hid/devices: ドライバ
      base(real, "driver", d, sizeof d);
      put("  %s driver %s\n", n[i], d);
    }
    free(n[i]);
  }
}

static void devchar(void) {
  static char *c[4096];
  int k = names("/sys/dev/char", c, 4096);
  put("/sys/dev/char (189:N, 13:N):\n");
  for (int i = 0; i < k; i++) {
    if (!strncmp(c[i], "189:", 4) || !strncmp(c[i], "13:", 3)) {
      char p[PATH_MAX], t[PATH_MAX] = {0};
      snprintf(p, sizeof p, "/sys/dev/char/%s", c[i]);
      readlink(p, t, sizeof t - 1);
      char *s = strstr(t, "/usb");
      put("  %s -> %s\n", c[i], s ? s + 1 : t);
    }
    free(c[i]);
  }
}

// USB のストレージ: /dev/sdX (番号)、/proc/partitions の sd、/sys/block の sd と /sys/bus/scsi/devices、/sys/class の
// scsi_host、scsi_disk (リンクの先は /usb から)
static void links(const char *title, const char *dir, const char *pre) {
  char *n[256];
  int k = names(dir, n, 256);
  put("%s:", title);
  if (k < 0)
    put(" %s", strerror(errno));
  put("\n");
  for (int i = 0; i < k; i++) {
    if (!strncmp(n[i], pre, strlen(pre))) {
      char p[PATH_MAX], t[PATH_MAX] = {0};
      snprintf(p, sizeof p, "%s/%s", dir, n[i]);
      readlink(p, t, sizeof t - 1);
      char *s = strstr(t, "/usb");
      put("  %s -> %s\n", n[i], s ? s + 1 : t);
    }
    free(n[i]);
  }
}

static void storage(void) {
  char *n[256];
  int k = names("/dev", n, 256);
  put("/dev/sd*:\n");
  for (int i = 0; i < k; i++) {
    char p[PATH_MAX];
    struct stat st;
    snprintf(p, sizeof p, "/dev/%s", n[i]);
    if (!strncmp(n[i], "sd", 2) && stat(p, &st) == 0)
      put("  %s %u:%u %o\n", n[i], major(st.st_rdev), minor(st.st_rdev), st.st_mode & 07777);
    free(n[i]);
  }
  FILE *f = fopen("/proc/partitions", "r");
  char l[256];
  put("/proc/partitions (sd):\n");
  while (f && fgets(l, sizeof l, f))
    if (strstr(l, " sd"))
      put("  %s", l);
  if (f)
    fclose(f);
  links("/sys/block (sd)", "/sys/block", "sd");
  links("/sys/bus/scsi/devices", "/sys/bus/scsi/devices", "");
  links("/sys/class/scsi_host", "/sys/class/scsi_host", "");
  links("/sys/class/scsi_disk", "/sys/class/scsi_disk", "");
}

static void take(void) {
  at = 0;
  snap[0] = 0;
  list("/sys/bus/usb/devices", "/sys/bus/usb/devices", 1);
  char *n[64];
  int k = names("/dev/bus/usb", n, 64);
  put("/dev/bus/usb:\n");
  for (int i = 0; i < k; i++) {
    char p[PATH_MAX];
    snprintf(p, sizeof p, "/dev/bus/usb/%s", n[i]);
    char *m[256];
    int l = names(p, m, 256);
    for (int j = 0; j < l; j++) {
      char q[PATH_MAX];
      struct stat st;
      snprintf(q, sizeof q, "%s/%s", p, m[j]);
      if (stat(q, &st) == 0)
        put("  %s/%s %u:%u %o\n", n[i], m[j], major(st.st_rdev), minor(st.st_rdev), st.st_mode & 07777);
      free(m[j]);
    }
    // ルートハブのポートの状態 (GetPortStatus。Linux の hub_wq が変わった印を消したあと)
    snprintf(p, sizeof p, "/dev/bus/usb/%s/001", n[i]);
    int fd = open(p, O_RDWR);
    unsigned char d[15] = {0};
    struct usbdevfs_ctrltransfer hd = {0xa0, 6, 0x2a00, 0, sizeof d, 5000, d};
    if (fd >= 0 && ioctl(fd, USBDEVFS_CONTROL, &hd) >= 3)
      for (int q = 1; q <= d[2]; q++) {
        unsigned char st[4];
        struct usbdevfs_ctrltransfer ps = {0xa3, 0, 0, q, 4, 5000, st};
        if (ioctl(fd, USBDEVFS_CONTROL, &ps) == 4)
          put("  %s port %d: %02x%02x %02x%02x\n", n[i], q, st[1], st[0], st[3], st[2]);
      }
    if (fd >= 0)
      close(fd);
    free(n[i]);
  }
  list("/sys/class/input", "/sys/class/input", 2);
  list("/dev/input", "/dev/input", 0);
  list("/sys/bus/hid/devices", "/sys/bus/hid/devices", 3);
  devchar();
  storage();
}

// 開いておいた装置
static struct {
  char path[64];
  int fd, usb, dead;
  struct usbdevfs_urb *urb;
} held[64];
static int nheld;

// usbfs: ドライバのない口の bulk の IN に転送を出しておく (答えのないうちは終わらない)
static struct usbdevfs_urb *pend(int fd) {
  unsigned char d[4096];
  long n = pread(fd, d, sizeof d, 0);
  for (long o = 18; o + 7 <= n && d[o] >= 2; o += d[o])
    if (d[o + 1] == 5 && (d[o + 3] & 3) == 2 && (d[o + 2] & 0x80)) {
      struct usbdevfs_urb *u = calloc(1, sizeof *u + 64);
      u->type = USBDEVFS_URB_TYPE_BULK;
      u->endpoint = d[o + 2];
      u->buffer = u + 1;
      u->buffer_length = 64;
      if (ioctl(fd, USBDEVFS_SUBMITURB, u) == 0)
        return u;
      free(u);
      return NULL;
    }
  return NULL;
}

static void hold(const char *dir, const char *pre, int usb) {
  char *n[256];
  int k = names(dir, n, 256);
  for (int i = 0; i < k; i++) {
    char p[64];
    snprintf(p, sizeof p, "%s/%s", dir, n[i]);
    int have = 0;
    for (int j = 0; j < nheld; j++)
      have |= held[j].fd >= 0 && !strcmp(held[j].path, p);
    if (!have && !strncmp(n[i], pre, strlen(pre)) && nheld < 64) {
      int fd = open(p, (usb == 1 ? O_RDWR : O_RDONLY) | O_NONBLOCK);
      if (fd >= 0) {
        snprintf(held[nheld].path, sizeof held[nheld].path, "%s", p);
        held[nheld].fd = fd;
        held[nheld].usb = usb;
        held[nheld].dead = 0;
        held[nheld].urb = usb == 1 ? pend(fd) : NULL;
        nheld++;
      }
    }
    free(n[i]);
  }
}

static void holdall(void) {
  hold("/dev/input", "event", 0);
  hold("/dev", "sd", 2);
  char *n[64];
  int k = names("/dev/bus/usb", n, 64);
  for (int i = 0; i < k; i++) {
    char p[PATH_MAX];
    snprintf(p, sizeof p, "/dev/bus/usb/%s", n[i]);
    hold(p, "", 1);
    free(n[i]);
  }
}

static const char *err(long r) {
  static char b[64];
  if (r < 0)
    snprintf(b, sizeof b, "%s", strerror(errno));
  else
    snprintf(b, sizeof b, "%ld", r);
  return b;
}

// 開いておいた fd: 読む、poll、ioctl (EVIOCGNAME か USBDEVFS_CONNECTINFO)。ENODEV になったものは閉じる
static void probe(void) {
  printf("held:\n");
  for (int i = 0; i < nheld; i++) {
    if (held[i].fd < 0)
      continue;
    char buf[512];
    long r = held[i].usb == 2 ? pread(held[i].fd, buf, 512, 0) : read(held[i].fd, buf, held[i].usb ? 18 : 24);
    printf("  %s (opened) read %s", held[i].path, err(r));
    struct pollfd p = {held[i].fd, POLLIN | POLLOUT, 0};
    poll(&p, 1, 0);
    printf(", poll %s%s%s%s", p.revents & POLLIN ? "IN " : "", p.revents & POLLOUT ? "OUT " : "", p.revents & POLLHUP ? "HUP " : "",
           p.revents & POLLERR ? "ERR " : "");
    if (held[i].usb == 2) {
      unsigned long long size = 0;
      long q = ioctl(held[i].fd, BLKGETSIZE64, &size);
      printf(", BLKGETSIZE64 %s", err(q));
      if (q == 0)
        printf(" %llu", size);
      // 外れたディスク (ディスク全体は大きさ 0、区画は読めない): 2 度目に見たら閉じる (それまでは sd とホストの
      // 番号が空かない)
      if ((q == 0 && size == 0) || r < 0)
        held[i].dead++;
    } else if (held[i].usb) {
      struct usbdevfs_connectinfo ci;
      long q = ioctl(held[i].fd, USBDEVFS_CONNECTINFO, &ci);
      printf(", CONNECTINFO %s", q < 0 ? err(q) : "ok");
      if (q == 0)
        printf(" devnum %u", ci.devnum);
      if (held[i].urb) {
        struct usbdevfs_urb *u = NULL;
        q = ioctl(held[i].fd, USBDEVFS_REAPURBNDELAY, &u);
        printf(", REAPURBNDELAY %s", err(q));
        if (q == 0)
          printf(" status %d actual %d", u->status, u->actual_length);
      }
    } else {
      char name[128] = {0};
      long q = ioctl(held[i].fd, EVIOCGNAME(sizeof name - 1), name);
      printf(", EVIOCGNAME %s", err(q));
      if (q > 0)
        printf(" \"%s\"", name);
    }
    printf("\n");
    if ((r < 0 && errno == ENODEV) || held[i].dead >= 2) {
      close(held[i].fd);
      held[i].fd = -1;
    }
  }
}

static void ready(int n) {
  char m[64];
  int k = snprintf(m, sizeof m, "<3>usbplug: ready %d\n", n);
  int fd = open("/dev/kmsg", O_WRONLY);
  if (fd >= 0) {
    write(fd, m, k);
    close(fd);
  }
  fd = open("/tmp/usbplug-ready", O_WRONLY | O_CREAT | O_TRUNC, 0644);
  if (fd >= 0) {
    k = snprintf(m, sizeof m, "%d\n", n);
    write(fd, m, k);
    close(fd);
  }
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  int steps = argc > 1 ? atoi(argv[1]) : 1;
  // 起こしたときの USB の装置を数えおわるのを待つ (1.5 秒かわらなくなるまで。10 秒まで)
  static char last[65536];
  for (int same = 0, t = 0; same < 3 && t < 20; t++) {
    take();
    same = !strcmp(snap, last) ? same + 1 : 0;
    strcpy(last, snap);
    usleep(500000);
  }
  printf("== start\n%s", last);
  holdall();
  probe();
  for (int s = 1; s <= steps; s++) {
    ready(s);
    // 変わって、1.5 秒そのままになるまで (60 秒まで)
    int changed = 0, same = 0;
    for (int t = 0; t < 600 && (!changed || same < 15); t++) {
      usleep(100000);
      take();
      if (strcmp(snap, last)) {
        changed = 1;
        same = 0;
        strcpy(last, snap);
      } else if (changed)
        same++;
    }
    printf("== step %d%s\n%s", s, changed ? "" : " (no change)", last);
    probe();
    holdall();
  }
  return 0;
}
