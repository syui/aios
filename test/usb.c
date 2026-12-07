// USB の装置の /sys (Linux の drivers/usb/core/sysfs.c、endpoint.c と drivers/hid/hid-core.c): /sys/bus/usb のならび
// (devices のリンク、drivers の中、ファイル) と、装置ごとのディレクトリ (usbN のルートハブ、N-P の装置、N-P:C.I の口。
// ファイルの中身と、driver・subsystem などのリンク)。口の下の HID の装置 (BBBB:VVVV:PPPP.NNNN)、端点 (ep_NN) とハブの
// ポート (usbN-portM) の中も。power/ と input/ の中はたどらない (名前だけ。入力の装置は test/sysclass.c)。そのあと
// /sys/bus/hid のならびと、/dev/bus/usb の中 (usbfs: 読んだ descriptor、位置、ioctl。ドライバのない口はつかんでみて /sys の
// ドライバも) と /sys/dev/char/189:N。
// aios は modprobe usbhid のあと test/ldiff.sh --root usb (AIOS_QEMU_ARGS='-device qemu-xhci -device usb-kbd ...'。ドライバの
// ない口は -device usb-ccid)、Linux は test/linux-vm.sh rootexec に同じ LINUX_QEMU_ARGS で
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

static void content(const char *p, int ind) {
  int fd = open(p, O_RDONLY);
  if (fd < 0) {
    printf("%*s  = %s\n", ind, "", strerror(errno));
    return;
  }
  static unsigned char b[8192];
  ssize_t n = 0, r = 0;
  while (n < (ssize_t)sizeof b && (r = read(fd, b + n, sizeof b - n)) > 0)
    n += r;
  int err = r < 0 ? errno : 0;
  close(fd);
  if (err && !n) {
    printf("%*s  = %s\n", ind, "", strerror(err));
    return;
  }
  printf("%*s  = \"", ind, "");
  for (ssize_t i = 0; i < n && i < 2048; i++)
    if (b[i] == '\n')
      printf("\\n");
    else if (b[i] >= 0x20 && b[i] < 0x7f)
      putchar(b[i]);
    else
      printf("\\x%02x", b[i]);
  printf("\"\n");
}

// 中もたどるディレクトリの名前: HID の装置 (BBBB:VVVV:PPPP.NNNN)、端点 (ep_NN)、ハブのポート (ルートハブの usbN-portM と、
// ハブの N-P.Q-portM)
static int deep_name(const char *n) {
  unsigned a, b, c, d;
  char e;
  if (strlen(n) == 19 && sscanf(n, "%4X:%4X:%4X.%4X", &a, &b, &c, &d) == 4)
    return 1;
  if (strlen(n) == 5 && sscanf(n, "ep_%2x%c", &a, &e) == 1)
    return 1;
  const char *p = strstr(n, "-port");
  return p && sscanf(p, "-port%u%c", &a, &e) == 1 && (!strncmp(n, "usb", 3) || (n[0] >= '0' && n[0] <= '9'));
}

// ディレクトリの中 (ファイルは中身も。ディレクトリは名前だけ、deep_name のものと、sub が 0 より大きいあいだは中も)
static void list(const char *dir, int ind, int sub) {
  char *n[256];
  int k = names(dir, n, 256);
  if (k < 0) {
    printf("%*s%s: %s\n", ind, "", dir, strerror(errno));
    return;
  }
  for (int i = 0; i < k; i++) {
    char p[PATH_MAX];
    snprintf(p, sizeof p, "%s/%s", dir, n[i]);
    struct stat st;
    if (lstat(p, &st) < 0) {
      printf("%*s%s: %s\n", ind, "", n[i], strerror(errno));
    } else if (S_ISLNK(st.st_mode)) {
      char t[PATH_MAX] = {0};
      readlink(p, t, sizeof t - 1);
      printf("%*s%s -> %s\n", ind, "", n[i], t);
    } else if (S_ISDIR(st.st_mode)) {
      printf("%*s%s/ %o\n", ind, "", n[i], st.st_mode & 07777);
      if (deep_name(n[i]) || sub > 0)
        list(p, ind + 2, sub - 1);
    } else {
      printf("%*s%s %o\n", ind, "", n[i], st.st_mode & 07777);
      if (st.st_mode & 0444)
        content(p, ind);
    }
    free(n[i]);
  }
}

static void hex(const unsigned char *b, ssize_t n) {
  for (ssize_t i = 0; i < n; i++)
    printf("%s%02x", i ? " " : "", b[i]);
  printf("\n");
}

// 答えか errno
static void res(const char *what, long r) {
  if (r < 0)
    printf("    %s = %s\n", what, strerror(errno));
  else
    printf("    %s = %ld\n", what, r);
}

// 口のドライバ (/sys の口の driver のリンクの名前)
static void sysdrv(const char *sys, int cfg, int ifnum) {
  char p[PATH_MAX], t[PATH_MAX] = {0};
  // 装置の N-P:C.I (ルートハブ usbN は N-0:C.I)
  const char *base = strrchr(sys, '/') + 1;
  if (strchr(base, '-'))
    snprintf(p, sizeof p, "%s/%s:%d.%d/driver", sys, base, cfg, ifnum);
  else
    snprintf(p, sizeof p, "%s/%s-0:%d.%d/driver", sys, base + 3, cfg, ifnum);
  if (readlink(p, t, sizeof t - 1) < 0)
    printf("    /sys driver = %s\n", strerror(errno));
  else
    printf("    /sys driver = %s\n", strrchr(t, '/') + 1);
}

// usbfs の 1 つの装置 (Linux の drivers/usb/core/devio.c): 読む、位置、ioctl、口をつかむ
static void usbfs(const char *p, unsigned ma, unsigned mi) {
  printf(" %s:\n", p);
  int fd = open(p, O_RDWR);
  if (fd < 0) {
    printf("    open = %s\n", strerror(errno));
    return;
  }
  unsigned char b[4096];
  ssize_t n = read(fd, b, sizeof b);
  printf("    read %zd: ", n);
  hex(b, n > 0 ? n : 0);
  res("read at end", read(fd, b, 16));
  unsigned char c[16];
  ssize_t k = pread(fd, c, 7, 15);
  printf("    pread 7 at 15 = %zd: ", k);
  hex(c, k > 0 ? k : 0);
  res("lseek SEEK_END", lseek(fd, 0, SEEK_END));
  res("lseek SEEK_SET 5", lseek(fd, 5, SEEK_SET));
  res("lseek SEEK_CUR 3", lseek(fd, 3, SEEK_CUR));
  k = read(fd, c, 4);
  printf("    read 4 = %zd: ", k);
  hex(c, k > 0 ? k : 0);
  res("lseek SEEK_DATA", lseek(fd, 0, 3));
  res("write", write(fd, "x", 1));
  struct pollfd pf = {fd, POLLIN | POLLOUT, 0};
  int pr = poll(&pf, 1, 0);
  printf("    poll = %d revents %x\n", pr, pf.revents);
  struct usbdevfs_connectinfo ci;
  memset(&ci, 0xaa, sizeof ci);
  if (ioctl(fd, USBDEVFS_CONNECTINFO, &ci) < 0)
    res("CONNECTINFO", -1);
  else
    printf("    CONNECTINFO = devnum %u slow %u\n", ci.devnum, ci.slow);
  struct usbdevfs_conninfo_ex cx;
  memset(&cx, 0xaa, sizeof cx);
  if (ioctl(fd, USBDEVFS_CONNINFO_EX(sizeof cx), &cx) < 0)
    res("CONNINFO_EX", -1);
  else
    printf("    CONNINFO_EX = size %u bus %u dev %u speed %u ports %u: %u %u\n", cx.size, cx.busnum, cx.devnum, cx.speed, cx.num_ports, cx.ports[0], cx.ports[1]);
  memset(&cx, 0xaa, sizeof cx);
  if (ioctl(fd, USBDEVFS_CONNINFO_EX(8), &cx) < 0)
    res("CONNINFO_EX(8)", -1);
  else
    printf("    CONNINFO_EX(8) = size %u bus %u dev %x\n", cx.size, cx.busnum, cx.devnum);
  res("CONNINFO_EX(2)", ioctl(fd, USBDEVFS_CONNINFO_EX(2), &cx));
  unsigned caps = 0;
  if (ioctl(fd, USBDEVFS_GET_CAPABILITIES, &caps) < 0)
    res("GET_CAPABILITIES", -1);
  else
    printf("    GET_CAPABILITIES = %#x\n", caps);
  res("GET_SPEED", ioctl(fd, USBDEVFS_GET_SPEED));
  res("unknown ioctl", ioctl(fd, _IO('U', 99)));
  res("TCGETS", ioctl(fd, 0x5401, b));
  // 口ごと (使っている設定の bNumInterfaces、口の番号は 0 から)
  char link[64], sys[PATH_MAX];
  snprintf(link, sizeof link, "/sys/dev/char/%u:%u", ma, mi);
  int havesys = realpath(link, sys) != NULL;
  int cfg = n > 18 + 5 ? b[18 + 5] : 0, nif = n > 18 + 4 ? b[18 + 4] : 0;
  for (int i = 0; i <= nif; i++) {
    struct usbdevfs_getdriver gd = {.interface = i};
    printf("   interface %d:\n", i);
    if (ioctl(fd, USBDEVFS_GETDRIVER, &gd) < 0)
      res("GETDRIVER", -1);
    else
      printf("    GETDRIVER = %s\n", gd.driver);
    unsigned u = i;
    int r = ioctl(fd, USBDEVFS_CLAIMINTERFACE, &u);
    res("CLAIMINTERFACE", r);
    if (r == 0) {
      res("CLAIMINTERFACE again", ioctl(fd, USBDEVFS_CLAIMINTERFACE, &u));
      if (ioctl(fd, USBDEVFS_GETDRIVER, &gd) == 0)
        printf("    GETDRIVER = %s\n", gd.driver);
      if (havesys)
        sysdrv(sys, cfg, i);
      // ほかの開いたものからは EBUSY。つかんだほうを閉じれば放す
      int fd2 = open(p, O_RDWR);
      res("CLAIMINTERFACE other", ioctl(fd2, USBDEVFS_CLAIMINTERFACE, &u));
      res("RELEASEINTERFACE other", ioctl(fd2, USBDEVFS_RELEASEINTERFACE, &u));
      res("RELEASEINTERFACE", ioctl(fd, USBDEVFS_RELEASEINTERFACE, &u));
      res("RELEASEINTERFACE again", ioctl(fd, USBDEVFS_RELEASEINTERFACE, &u));
      if (havesys)
        sysdrv(sys, cfg, i);
      res("CLAIMINTERFACE", ioctl(fd, USBDEVFS_CLAIMINTERFACE, &u));
      close(fd);
      fd = open(p, O_RDWR);
      res("CLAIMINTERFACE other after close", ioctl(fd2, USBDEVFS_CLAIMINTERFACE, &u));
      close(fd2);
      // DROP_PRIVILEGES のあとは許した口だけ
      unsigned mask = ~(1u << i);
      res("DROP_PRIVILEGES", ioctl(fd, USBDEVFS_DROP_PRIVILEGES, &mask));
      res("CLAIMINTERFACE dropped", ioctl(fd, USBDEVFS_CLAIMINTERFACE, &u));
      close(fd);
      fd = open(p, O_RDWR);
    }
  }
  unsigned u = 64;
  res("CLAIMINTERFACE 64", ioctl(fd, USBDEVFS_CLAIMINTERFACE, &u));
  res("RELEASEINTERFACE 64", ioctl(fd, USBDEVFS_RELEASEINTERFACE, &u));
  u = 9;
  res("RELEASEINTERFACE 9", ioctl(fd, USBDEVFS_RELEASEINTERFACE, &u));
  close(fd);
  // 読むだけで開くと ioctl は EPERM
  fd = open(p, O_RDONLY);
  res("O_RDONLY GET_SPEED", ioctl(fd, USBDEVFS_GET_SPEED));
  res("O_RDONLY unknown ioctl", ioctl(fd, _IO('U', 99)));
  n = read(fd, b, 18);
  printf("    O_RDONLY read %zd\n", n);
  close(fd);
}

// dir の中の数
static int count(const char *dir) {
  char *n[256];
  int k = names(dir, n, 256);
  for (int i = 0; i < k; i++)
    free(n[i]);
  return k;
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  // USB の装置を数えおわるのを待つ (USB と HID の装置の数が 1.5 秒かわらなくなるまで。10 秒まで)
  for (int last = -2, same = 0, t = 0; same < 3 && t < 20; t++) {
    int c = count("/sys/bus/usb/devices") * 100 + count("/sys/bus/hid/devices");
    same = c == last ? same + 1 : 0;
    last = c;
    usleep(500000);
  }
  // /sys/bus/usb: devices と drivers の中 (リンクとファイル)
  printf("/sys/bus/usb:\n");
  list("/sys/bus/usb", 2, 2);
  // 装置ごと (名前の順): その場所と中
  char *n[256];
  int k = names("/sys/bus/usb/devices", n, 256);
  for (int i = 0; i < k; i++) {
    char p[PATH_MAX], real[PATH_MAX];
    snprintf(p, sizeof p, "/sys/bus/usb/devices/%s", n[i]);
    if (!realpath(p, real))
      printf("%s: %s\n", n[i], strerror(errno));
    else {
      printf("%s at %s\n", n[i], real);
      list(real, 2, 0);
    }
    free(n[i]);
  }
  // /sys/bus/hid (HID の装置と、つかんでいるドライバ)
  printf("/sys/bus/hid:\n");
  list("/sys/bus/hid", 2, 2);
  // /dev/bus/usb/BBB/DDD (usbfs の文字デバイス: 189 の major)
  printf("/dev/bus/usb:\n");
  k = names("/dev/bus/usb", n, 256);
  for (int i = 0; i < k; i++) {
    char p[PATH_MAX];
    snprintf(p, sizeof p, "/dev/bus/usb/%s", n[i]);
    char *m[256];
    int l = names(p, m, 256);
    for (int j = 0; j < l; j++) {
      char q[PATH_MAX];
      snprintf(q, sizeof q, "%s/%s", p, m[j]);
      struct stat st;
      if (stat(q, &st) == 0) {
        printf("  %s/%s %s %o %u:%u\n", n[i], m[j], S_ISCHR(st.st_mode) ? "char" : "other", st.st_mode & 07777, major(st.st_rdev), minor(st.st_rdev));
        usbfs(q, major(st.st_rdev), minor(st.st_rdev));
      }
      free(m[j]);
    }
    free(n[i]);
  }
  // /sys/dev/char/189:N (usbfs の番号から装置へ)
  static char *c[4096];
  k = names("/sys/dev/char", c, 4096);
  printf("/sys/dev/char (189:N):\n");
  for (int i = 0; i < k; i++) {
    if (!strncmp(c[i], "189:", 4)) {
      char p[PATH_MAX], t[PATH_MAX] = {0};
      snprintf(p, sizeof p, "/sys/dev/char/%s", c[i]);
      readlink(p, t, sizeof t - 1);
      printf("%s -> %s\n", c[i], t);
    }
    free(c[i]);
  }
  return 0;
}
