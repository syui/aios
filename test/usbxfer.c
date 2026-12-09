// usbfs の転送 (Linux の drivers/usb/core/devio.c の proc_control、proc_bulk、proc_submiturb、proc_reapurb、
// proc_unlinkurb): /dev/bus/usb の装置ごとに、USBDEVFS_CONTROL (標準の GET_DESCRIPTOR、GET_STATUS、
// GET_CONFIGURATION、口と端点あての要求: ドライバのある口は EBUSY、ない口はつかむ。ベンダーの要求は装置しだいで
// STALL: EPIPE。wLength が大きすぎる、data がない、読むだけで開いた)。BULK の端点のある装置 (usb-ccid) は
// USBDEVFS_BULK で CCID の GetSlotStatus を送って答えを読む (ないものを読むと ETIMEDOUT)。そのあと SUBMITURB と
// REAPURB / REAPURBNDELAY (制御と bulk。終わったものがあれば poll は POLLOUT。2 ページの制御転送と SHORT_NOT_OK)、
// DISCARDURB (待っている bulk の IN をとりけす。出したまま閉じたあとも使える)。ハブには GetHubStatus、
// GetHubDescriptor、GetPortStatus。CLEAR_HALT、RESETEP、SETINTERFACE、SETCONFIGURATION
// 装置は test/usb.c と同じ (AIOS_QEMU_ARGS / LINUX_QEMU_ARGS='-device qemu-xhci,p2=8,p3=8 -device usb-kbd ...
// -device usb-ccid'。aios は modprobe usbhid のあと test/ldiff.sh --root usbxfer)
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/usbdevice_fs.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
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

static void hex(const unsigned char *b, long n) {
  for (long i = 0; i < n && i < 64; i++)
    printf("%02x", b[i]);
  printf("%s\n", n > 64 ? "..." : "");
}

static void res(const char *what, long r) {
  if (r < 0)
    printf("    %s = %s\n", what, strerror(errno));
  else
    printf("    %s = %ld\n", what, r);
}

// 制御転送 (IN なら読んだものも出す)
static long ctrl(int fd, const char *what, int rt, int req, int value, int index, int len, int show) {
  unsigned char b[8192];
  memset(b, 0xee, sizeof b);
  struct usbdevfs_ctrltransfer c = {.bRequestType = rt, .bRequest = req, .wValue = value, .wIndex = index, .wLength = len, .timeout = 1000, .data = b};
  long r = ioctl(fd, USBDEVFS_CONTROL, &c);
  if (r < 0 || !show || !(rt & 0x80)) {
    res(what, r);
  } else {
    printf("    %s = %ld: ", what, r);
    hex(b, r);
  }
  return r;
}

// 口 ifnum のドライバ (/sys)
static void sysdrv(const char *dev, int ifnum) {
  char p[PATH_MAX], t[PATH_MAX] = {0};
  snprintf(p, sizeof p, "/sys/bus/usb/devices/%s:1.%d/driver", dev, ifnum);
  if (readlink(p, t, sizeof t - 1) < 0)
    printf("    /sys %s:1.%d driver = %s\n", dev, ifnum, strerror(errno));
  else
    printf("    /sys %s:1.%d driver = %s\n", dev, ifnum, strrchr(t, '/') + 1);
}

static long bulk(int fd, const char *what, unsigned ep, void *data, unsigned len, unsigned tmo) {
  struct usbdevfs_bulktransfer t = {.ep = ep, .len = len, .timeout = tmo, .data = data};
  long r = ioctl(fd, USBDEVFS_BULK, &t);
  if (r < 0 || !(ep & 0x80))
    res(what, r);
  else {
    printf("    %s = %ld: ", what, r);
    hex(data, r);
  }
  return r;
}

static void reap(int fd, const char *what, int nodelay) {
  struct usbdevfs_urb *u = NULL;
  long r = ioctl(fd, nodelay ? USBDEVFS_REAPURBNDELAY : USBDEVFS_REAPURB, &u);
  if (r < 0) {
    res(what, r);
    return;
  }
  printf("    %s = %ld: urb %s status %d actual %d: ", what, r, u ? (char *)u->usercontext : "?", u ? u->status : 0, u ? u->actual_length : 0);
  if (u) {
    int off = u->type == USBDEVFS_URB_TYPE_CONTROL ? 8 : 0;
    hex((unsigned char *)u->buffer + off, u->endpoint & 0x80 || u->type == USBDEVFS_URB_TYPE_CONTROL ? u->actual_length : 0);
  } else
    printf("\n");
}

static void pollres(int fd, const char *what) {
  struct pollfd p = {fd, POLLIN | POLLOUT, 0};
  int n = poll(&p, 1, 0);
  printf("    %s = %d revents %x\n", what, n, p.revents);
}

static void dev(const char *path, const char *sysname) {
  printf("%s (%s):\n", path, sysname);
  int fd = open(path, O_RDWR);
  if (fd < 0) {
    printf("    open = %s\n", strerror(errno));
    return;
  }
  unsigned char d[4096];
  long n = read(fd, d, sizeof d);
  if (n < 18)
    return;
  // 標準の要求 (装置あて)
  ctrl(fd, "GET_DESCRIPTOR device 18", 0x80, 6, 0x100, 0, 18, 1);
  ctrl(fd, "GET_DESCRIPTOR device 8", 0x80, 6, 0x100, 0, 8, 1);
  ctrl(fd, "GET_DESCRIPTOR device 64", 0x80, 6, 0x100, 0, 64, 1);
  ctrl(fd, "GET_DESCRIPTOR config 9", 0x80, 6, 0x200, 0, 9, 1);
  ctrl(fd, "GET_DESCRIPTOR config 4096", 0x80, 6, 0x200, 0, 4096, 1);
  ctrl(fd, "GET_DESCRIPTOR string 0", 0x80, 6, 0x300, 0, 255, 1);
  if (d[15])
    ctrl(fd, "GET_DESCRIPTOR iProduct", 0x80, 6, 0x300 | d[15], 0x409, 255, 1);
  ctrl(fd, "GET_DESCRIPTOR string 0x77", 0x80, 6, 0x377, 0x409, 255, 1);
  ctrl(fd, "GET_DESCRIPTOR qualifier", 0x80, 6, 0x600, 0, 10, 1);
  ctrl(fd, "GET_STATUS device", 0x80, 0, 0, 0, 2, 1);
  ctrl(fd, "GET_CONFIGURATION", 0x80, 8, 0, 0, 1, 1);
  ctrl(fd, "vendor IN", 0xc0, 1, 0, 0, 4, 1);
  ctrl(fd, "wLength 5000", 0x80, 6, 0x100, 0, 5000, 1);
  struct usbdevfs_ctrltransfer c = {.bRequestType = 0x80, .bRequest = 6, .wValue = 0x100, .wLength = 18, .timeout = 1000, .data = NULL};
  res("data NULL", ioctl(fd, USBDEVFS_CONTROL, &c));
  c.data = (void *)1;
  res("data bad", ioctl(fd, USBDEVFS_CONTROL, &c));
  // 口と端点あて (ドライバのある口は EBUSY、ない口はつかむ)
  int nif = n > 18 + 4 ? d[18 + 4] : 0;
  for (int i = 0; i < nif; i++) {
    char w[64];
    snprintf(w, sizeof w, "GET_STATUS interface %d", i);
    ctrl(fd, w, 0x81, 0, 0, i, 2, 1);
    if (strncmp(sysname, "usb", 3))
      sysdrv(sysname, i);
  }
  ctrl(fd, "GET_STATUS interface 9", 0x81, 0, 0, 9, 2, 1);
  ctrl(fd, "GET_STATUS endpoint 0", 0x82, 0, 0, 0, 2, 1);
  ctrl(fd, "GET_STATUS endpoint 0x80", 0x82, 0, 0, 0x80, 2, 1);
  ctrl(fd, "GET_STATUS endpoint 0x8f", 0x82, 0, 0, 0x8f, 2, 1);
  // 端点 (使っている設定の中の bulk)
  int bin = 0, bout = 0, iin = 0;
  for (long o = 18; o + 2 <= n && d[o] >= 2; o += d[o])
    if (d[o + 1] == 5 && d[o] >= 7) {
      int a = d[o + 2], t = d[o + 3] & 3;
      if (t == 2 && (a & 0x80) && !bin)
        bin = a;
      if (t == 2 && !(a & 0x80) && !bout)
        bout = a;
      if (t == 3 && (a & 0x80) && !iin)
        iin = a;
    }
  unsigned char b[512];
  if (iin && !bin) {
    bulk(fd, "BULK interrupt IN", iin, b, 8, 100);
  }
  bulk(fd, "BULK ep 0x0f", 0x0f, b, 8, 100);
  if (bin && bout) {
    // CCID の PC_to_RDR_GetSlotStatus (slot 0、seq 1) と RDR_to_PC_SlotStatus
    unsigned char m[10] = {0x65, 0, 0, 0, 0, 0, 1, 0, 0, 0};
    bulk(fd, "BULK OUT GetSlotStatus", bout, m, 10, 1000);
    bulk(fd, "BULK IN", bin, b, sizeof b, 1000);
    bulk(fd, "BULK IN nothing", bin, b, sizeof b, 200);
    bulk(fd, "BULK IN len 0", bin, b, 0, 200);
    if (strncmp(sysname, "usb", 3))
      sysdrv(sysname, 0);
  }
  // 非同期 (SUBMITURB と REAPURB)
  struct usbdevfs_urb *u = calloc(1, sizeof *u + 8 + 64);
  unsigned char *ub = (unsigned char *)(u + 1);
  ub[0] = 0x80, ub[1] = 6, ub[2] = 0, ub[3] = 1, ub[4] = 0, ub[5] = 0, ub[6] = 18, ub[7] = 0;
  u->type = USBDEVFS_URB_TYPE_CONTROL;
  u->buffer = ub;
  u->buffer_length = 8 + 18;
  u->usercontext = "ctrl";
  pollres(fd, "poll before");
  res("REAPURBNDELAY none", ioctl(fd, USBDEVFS_REAPURBNDELAY, &u));
  long r = ioctl(fd, USBDEVFS_SUBMITURB, u);
  res("SUBMITURB control", r);
  if (r == 0) {
    usleep(100000);
    pollres(fd, "poll done");
    reap(fd, "REAPURBNDELAY", 1);
    pollres(fd, "poll after");
  }
  // 2 ページの制御転送 (短く終わる) と、SHORT_NOT_OK なら EREMOTEIO
  struct usbdevfs_urb *g = calloc(1, sizeof *g + 8 + 8192);
  unsigned char *gb = (unsigned char *)(g + 1);
  gb[0] = 0x80, gb[1] = 6, gb[2] = 0, gb[3] = 2, gb[4] = 0, gb[5] = 0, gb[6] = 0, gb[7] = 0x20;
  g->type = USBDEVFS_URB_TYPE_CONTROL;
  g->buffer = gb;
  g->buffer_length = 8 + 8192;
  g->usercontext = "ctrl 8192";
  res("SUBMITURB control 8192", ioctl(fd, USBDEVFS_SUBMITURB, g));
  reap(fd, "REAPURB", 0);
  g->flags = USBDEVFS_URB_SHORT_NOT_OK;
  g->usercontext = "ctrl short_not_ok";
  res("SUBMITURB control SHORT_NOT_OK", ioctl(fd, USBDEVFS_SUBMITURB, g));
  reap(fd, "REAPURB", 0);
  g->flags = 0x100;
  res("SUBMITURB flags 0x100", ioctl(fd, USBDEVFS_SUBMITURB, g));
  struct usbdevfs_urb bad = {.type = USBDEVFS_URB_TYPE_CONTROL, .buffer = ub, .buffer_length = 4};
  res("SUBMITURB control short", ioctl(fd, USBDEVFS_SUBMITURB, &bad));
  bad.type = 9;
  res("SUBMITURB type 9", ioctl(fd, USBDEVFS_SUBMITURB, &bad));
  if (bin && bout) {
    struct usbdevfs_urb *o = calloc(1, sizeof *o + 16), *i = calloc(1, sizeof *i + 64);
    unsigned char m[10] = {0x65, 0, 0, 0, 0, 0, 2, 0, 0, 0};
    memcpy(o + 1, m, 10);
    o->type = i->type = USBDEVFS_URB_TYPE_BULK;
    o->endpoint = bout;
    o->buffer = o + 1;
    o->buffer_length = 10;
    o->usercontext = "bulk out";
    i->endpoint = bin;
    i->buffer = i + 1;
    i->buffer_length = 64;
    i->usercontext = "bulk in";
    res("SUBMITURB bulk in", ioctl(fd, USBDEVFS_SUBMITURB, i));
    res("SUBMITURB bulk out", ioctl(fd, USBDEVFS_SUBMITURB, o));
    reap(fd, "REAPURB", 0);
    reap(fd, "REAPURB", 0);
    // 来ない IN をとりけす
    i->usercontext = "bulk in 2";
    res("SUBMITURB bulk in 2", ioctl(fd, USBDEVFS_SUBMITURB, i));
    usleep(100000);
    res("REAPURBNDELAY pending", ioctl(fd, USBDEVFS_REAPURBNDELAY, &u));
    res("DISCARDURB", ioctl(fd, USBDEVFS_DISCARDURB, i));
    reap(fd, "REAPURB discarded", 0);
    res("DISCARDURB again", ioctl(fd, USBDEVFS_DISCARDURB, i));
    // 出したまま閉じても (とりやめる)、つぎに開いたときに使える
    i->usercontext = "bulk in 3";
    res("SUBMITURB bulk in 3", ioctl(fd, USBDEVFS_SUBMITURB, i));
    close(fd);
    fd = open(path, O_RDWR);
    unsigned char m3[10] = {0x65, 0, 0, 0, 0, 0, 3, 0, 0, 0};
    bulk(fd, "BULK OUT after close", bout, m3, 10, 1000);
    bulk(fd, "BULK IN after close", bin, b, sizeof b, 1000);
  }
  // ハブの class の要求 (lsusb -v が読むもの: ルートハブは Linux の xhci_hub_control、ハブは装置が答える)
  if (d[4] == 9) {
    ctrl(fd, "GetHubStatus", 0xa0, 0, 0, 0, 4, 1);
    ctrl(fd, "GetHubDescriptor 0x29", 0xa0, 6, 0x2900, 0, 255, 1);
    ctrl(fd, "GetHubDescriptor 0x29 7", 0xa0, 6, 0x2900, 0, 7, 1);
    ctrl(fd, "GetHubDescriptor 0x2a", 0xa0, 6, 0x2a00, 0, 255, 1);
    for (int p = 0; p <= 9; p++) {
      char w[64];
      snprintf(w, sizeof w, "GetPortStatus %d", p);
      ctrl(fd, w, 0xa3, 0, 0, p, 4, 1);
    }
    ctrl(fd, "GetPortStatus 1 ext", 0xa3, 0, 2, 1, 8, 1);
    ctrl(fd, "GetPortStatus 1 value 1", 0xa3, 0, 1, 1, 8, 1);
  }
  // 端点と口と設定 (Linux の proc_clearhalt、proc_resetep、proc_setintf、proc_setconfig: ドライバのある口は EBUSY、
  // 設定はどの口もドライバがない (usbfs もつかんでいない) ときだけ。同じ設定なら usb_reset_configuration)
  unsigned int e = bin ? bin : 0x81;
  res("CLEAR_HALT", ioctl(fd, USBDEVFS_CLEAR_HALT, &e));
  res("RESETEP", ioctl(fd, USBDEVFS_RESETEP, &e));
  e = 0x0f;
  res("CLEAR_HALT 0x0f", ioctl(fd, USBDEVFS_CLEAR_HALT, &e));
  res("RESETEP 0x0f", ioctl(fd, USBDEVFS_RESETEP, &e));
  struct usbdevfs_setinterface si = {0, 0};
  res("SETINTERFACE 0 0", ioctl(fd, USBDEVFS_SETINTERFACE, &si));
  si.altsetting = 1;
  res("SETINTERFACE 0 1", ioctl(fd, USBDEVFS_SETINTERFACE, &si));
  si.interface = 9, si.altsetting = 0;
  res("SETINTERFACE 9 0", ioctl(fd, USBDEVFS_SETINTERFACE, &si));
  int cfg = 1;
  res("SETCONFIGURATION 1", ioctl(fd, USBDEVFS_SETCONFIGURATION, &cfg));
  if (bin && bout) {
    unsigned int i0 = 0;
    res("RELEASEINTERFACE 0", ioctl(fd, USBDEVFS_RELEASEINTERFACE, &i0));
    if (strncmp(sysname, "usb", 3))
      sysdrv(sysname, 0);
    res("SETCONFIGURATION 1 released", ioctl(fd, USBDEVFS_SETCONFIGURATION, &cfg));
    cfg = 2;
    res("SETCONFIGURATION 2", ioctl(fd, USBDEVFS_SETCONFIGURATION, &cfg));
    unsigned char m4[10] = {0x65, 0, 0, 0, 0, 0, 4, 0, 0, 0};
    bulk(fd, "BULK OUT after SETCONFIGURATION", bout, m4, 10, 1000);
    bulk(fd, "BULK IN after SETCONFIGURATION", bin, b, sizeof b, 1000);
    if (strncmp(sysname, "usb", 3))
      sysdrv(sysname, 0);
  }
  close(fd);
  // 読むだけで開くと EPERM
  fd = open(path, O_RDONLY);
  ctrl(fd, "O_RDONLY GET_STATUS", 0x80, 0, 0, 0, 2, 1);
  close(fd);
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  // USB の装置を数えおわるのを待つ (test/usb.c と同じ)
  for (int last = -2, same = 0, t = 0; same < 3 && t < 20; t++) {
    char *n[256];
    int c = names("/sys/bus/usb/devices", n, 256);
    for (int i = 0; i < c; i++)
      free(n[i]);
    same = c == last ? same + 1 : 0;
    last = c;
    usleep(500000);
  }
  // /sys/bus/usb/devices の装置 (口でないもの) を名前の順に、その /dev/bus/usb/BBB/DDD で
  char *n[256];
  int k = names("/sys/bus/usb/devices", n, 256);
  for (int i = 0; i < k; i++) {
    if (!strchr(n[i], ':')) {
      char p[PATH_MAX], v[32] = {0}, w[32] = {0}, q[PATH_MAX];
      snprintf(p, sizeof p, "/sys/bus/usb/devices/%s/busnum", n[i]);
      FILE *f = fopen(p, "r");
      if (f) {
        fgets(v, sizeof v, f);
        fclose(f);
      }
      snprintf(p, sizeof p, "/sys/bus/usb/devices/%s/devnum", n[i]);
      f = fopen(p, "r");
      if (f) {
        fgets(w, sizeof w, f);
        fclose(f);
      }
      snprintf(q, sizeof q, "/dev/bus/usb/%03d/%03d", atoi(v), atoi(w));
      dev(q, n[i]);
    }
    free(n[i]);
  }
  return 0;
}
