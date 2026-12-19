// PCI の IO の BAR を /sys/bus/pci/devices/*/resourceN で読む (カーネル: drivers/bus/pci.rs の bar_rw。Linux の pci_resource_io)
//   virtio の前の形の口 (QEMU の virtio-*-pci): はじめの 4 バイトは装置の機能、18 バイト目は状態 (ドライバがいれば 0 でない)。
//   x86_64 ではポートなのに、その番号の物理メモリを読み書きしていた。root で。IO の BAR のあるものがなければ何もしない
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static int bad;
static void is(const char *dev, const char *what, int ok, long got) {
  printf("%s %s %s (%#lx)\n", ok ? "ok" : "FAIL", dev, what, got);
  bad += !ok;
}

int main(void) {
  DIR *d = opendir("/sys/bus/pci/devices");
  int seen = 0;
  for (struct dirent *e; d && (e = readdir(d));) {
    char p[300], line[100];
    unsigned vendor = 0;
    snprintf(p, sizeof p, "/sys/bus/pci/devices/%s/vendor", e->d_name);
    FILE *f = fopen(p, "r");
    if (!f)
      continue;
    fscanf(f, "%x", &vendor), fclose(f);
    if (vendor != 0x1af4)
      continue;
    snprintf(p, sizeof p, "/sys/bus/pci/devices/%s/resource", e->d_name);
    if (!(f = fopen(p, "r")))
      continue;
    for (int k = 0; k < 6 && fgets(line, sizeof line, f); k++) {
      unsigned long a = 0, b = 0, flags = 0;
      sscanf(line, "%lx %lx %lx", &a, &b, &flags);
      if (!(flags & 0x100) || a == 0)
        continue;
      seen++;
      snprintf(p, sizeof p, "/sys/bus/pci/devices/%s/resource%d", e->d_name, k);
      int fd = open(p, O_RDONLY);
      if (fd < 0) {
        is(e->d_name, strerror(errno), 0, errno);
        continue;
      }
      uint32_t v = 0, w = 0;
      uint8_t s = 0;
      long n = pread(fd, &v, 4, 0), m = pread(fd, &w, 4, 0);
      // VIRTIO_F_NOTIFY_ON_EMPTY (24) と INDIRECT_DESC (28) は、QEMU のものにいつもある
      is(e->d_name, "features", n == 4 && m == 4 && v == w && v != ~0u && v >> 28 & 1, v);
      n = pread(fd, &s, 1, 18);
      is(e->d_name, "status", n == 1 && s & 4 && s != 0xff, s);
      is(e->d_name, "3 bytes are refused", pread(fd, &v, 3, 0) < 0 && errno == EINVAL, errno);
      is(e->d_name, "past the end", pread(fd, &v, 4, b - a + 1) == 0, b - a + 1);
      close(fd);
    }
    fclose(f);
  }
  if (!seen)
    printf("no virtio device with an I/O BAR\n");
  printf("pciio: %d failed\n", bad);
  return bad != 0;
}
