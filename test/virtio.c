// virtio の装置の /sys (Linux の drivers/virtio/virtio.c): /sys/bus/virtio のならび (devices のリンク、drivers の中、
// ファイル) と、装置ごとの virtioN のディレクトリ (どこの下か: virtio-mmio の platform の装置か PCI の装置か。device、
// vendor、status、features、modalias、uevent の中身と、driver と subsystem のリンク)。virtioN の下のディレクトリ (block、
// net、input など: ドライバが置くもの) はたどらない。virtio-mmio なら、その platform の装置の中も (DTB は ADDR.virtio_mmio、
// ACPI は LNRO0005:NN)。aios は test/ldiff.sh --root virtio (AIOS_VIRTIO=pci で PCI に)、Linux は test/linux-vm.sh rootexec
// に LINUX_QEMU_ARGS で同じ装置を
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int cmp(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

static void content(const char *p, int depth) {
  int fd = open(p, O_RDONLY);
  if (fd < 0) {
    printf("%*s  = %s\n", depth * 2, "", strerror(errno));
    return;
  }
  static unsigned char b[8192];
  ssize_t n = 0, r = 0;
  while (n < (ssize_t)sizeof b && (r = read(fd, b + n, sizeof b - n)) > 0)
    n += r;
  int err = r < 0 ? errno : 0;
  close(fd);
  if (err && !n) {
    printf("%*s  = %s\n", depth * 2, "", strerror(err));
    return;
  }
  printf("%*s  = \"", depth * 2, "");
  for (ssize_t i = 0; i < n && i < 4096; i++)
    if (b[i] == '\n')
      printf("\\n");
    else if (b[i] >= 0x20 && b[i] < 0x7f)
      putchar(b[i]);
    else
      printf("\\x%02x", b[i]);
  printf("\"\n");
}

// deep でなければ、中のディレクトリは名前だけ
static void walk(const char *dir, int depth, int deep) {
  DIR *d = opendir(dir);
  if (!d) {
    printf("%*s%s: %s\n", depth * 2, "", dir, strerror(errno));
    return;
  }
  char *names[256];
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < 256)
    if (strcmp(e->d_name, ".") && strcmp(e->d_name, ".."))
      names[n++] = strdup(e->d_name);
  closedir(d);
  qsort(names, n, sizeof(char *), cmp);
  for (int i = 0; i < n; i++) {
    char p[1024];
    snprintf(p, sizeof p, "%s/%s", dir, names[i]);
    struct stat st;
    if (lstat(p, &st) < 0) {
      printf("%*s%s: %s\n", depth * 2, "", names[i], strerror(errno));
    } else if (S_ISLNK(st.st_mode)) {
      char t[512] = {0};
      readlink(p, t, sizeof t - 1);
      printf("%*s%s -> %s\n", depth * 2, "", names[i], t);
    } else if (S_ISDIR(st.st_mode)) {
      printf("%*s%s/ %o\n", depth * 2, "", names[i], st.st_mode & 07777);
      if (deep)
        walk(p, depth + 1, deep);
    } else {
      printf("%*s%s %o size %lld\n", depth * 2, "", names[i], st.st_mode & 07777, (long long)st.st_size);
      if (st.st_mode & 0444)
        content(p, depth);
    }
    free(names[i]);
  }
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  walk("/sys/bus/virtio", 0, 1);
  // 装置ごと (名前の順): その場所と中
  DIR *d = opendir("/sys/bus/virtio/devices");
  if (!d)
    return 1;
  char *names[64];
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < 64)
    if (e->d_name[0] != '.')
      names[n++] = strdup(e->d_name);
  closedir(d);
  qsort(names, n, sizeof(char *), cmp);
  for (int i = 0; i < n; i++) {
    char p[512], real[4096];
    snprintf(p, sizeof p, "/sys/bus/virtio/devices/%s", names[i]);
    if (!realpath(p, real)) {
      printf("%s: %s\n", names[i], strerror(errno));
      continue;
    }
    printf("%s at %s\n", names[i], real);
    walk(real, 1, 0);
    // つないでいる装置 (virtio-mmio の platform の装置か PCI の装置) の driver
    char up[4200], t[512] = {0};
    snprintf(up, sizeof up, "%s/../driver", real);
    printf("  ../driver -> %s\n", readlink(up, t, sizeof t - 1) < 0 ? strerror(errno) : t);
    // platform の装置 (virtio-mmio: DTB は ADDR.virtio_mmio、ACPI は LNRO0005:NN) なら、その中も
    char sub[4200], st[512] = {0};
    snprintf(sub, sizeof sub, "%s/../subsystem", real);
    if (readlink(sub, st, sizeof st - 1) > 0 && strstr(st, "/bus/platform")) {
      char par[4200];
      snprintf(par, sizeof par, "%s/..", real);
      printf("  ../ (platform):\n");
      walk(par, 2, 0);
    }
    free(names[i]);
  }
  return 0;
}
