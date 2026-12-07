// USB の装置の /sys (Linux の drivers/usb/core/sysfs.c、endpoint.c と drivers/hid/hid-core.c): /sys/bus/usb のならび
// (devices のリンク、drivers の中、ファイル) と、装置ごとのディレクトリ (usbN のルートハブ、N-P の装置、N-P:C.I の口。
// ファイルの中身と、driver・subsystem などのリンク)。口の下の HID の装置 (BBBB:VVVV:PPPP.NNNN)、端点 (ep_NN) とハブの
// ポート (usbN-portM) の中も。power/ と input/ の中はたどらない (名前だけ。入力の装置は test/sysclass.c)。最後に
// /sys/bus/hid のならびと /dev/bus/usb の中。
// aios は modprobe usbhid のあと test/ldiff.sh --root usb (AIOS_QEMU_ARGS='-device qemu-xhci -device usb-kbd ...')、Linux は
// test/linux-vm.sh rootexec に同じ LINUX_QEMU_ARGS で
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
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

// 中もたどるディレクトリの名前: HID の装置 (BBBB:VVVV:PPPP.NNNN)、端点 (ep_NN)、ハブのポート (usbN-portM)
static int deep_name(const char *n) {
  unsigned a, b, c, d;
  char e;
  if (strlen(n) == 19 && sscanf(n, "%4X:%4X:%4X.%4X", &a, &b, &c, &d) == 4)
    return 1;
  if (strlen(n) == 5 && sscanf(n, "ep_%2x%c", &a, &e) == 1)
    return 1;
  return sscanf(n, "usb%u-port%u%c", &a, &b, &e) == 2;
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
      if (stat(q, &st) == 0)
        printf("  %s/%s %s %o %u:%u\n", n[i], m[j], S_ISCHR(st.st_mode) ? "char" : "other", st.st_mode & 07777, major(st.st_rdev), minor(st.st_rdev));
      free(m[j]);
    }
    free(n[i]);
  }
  return 0;
}
