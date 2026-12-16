// ACPI の AML を動かした答えを /sys でくらべる (test/aml-ssdt.py の SSDT をわたして): /sys/bus/acpi
// の AIOS000N:00 (と ARG のもの) ごとに、path、hid、uid、description、status (読むたびに _STA を動かす: 2 度読む)、
// modalias と、/sys/bus/platform/devices に同じ名前の装置があるか (_CRS を動かせたか: Linux の
// acpi_create_platform_device)。
// aios は test/acpi-boot.sh の AIOS_ACPI_CMD、Linux は LINUX_EFI=1 LINUX_ACPI=1 test/linux-vm.sh rootexec で
// (aarch64-linux-gnu-gcc -O2 -static -o aml test/aml.c)
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int cmp(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

static void show(const char *dir, const char *f) {
  char p[512], b[4096];
  snprintf(p, sizeof p, "%s/%s", dir, f);
  int fd = open(p, O_RDONLY);
  if (fd < 0) {
    printf("  %s: %s\n", f, strerror(errno));
    return;
  }
  ssize_t n = read(fd, b, sizeof b - 1);
  int e = errno;
  close(fd);
  if (n < 0) {
    printf("  %s: read %s\n", f, strerror(e));
    return;
  }
  b[n] = 0;
  if (n > 0 && b[n - 1] == '\n')
    b[n - 1] = 0;
  printf("  %s = %s\n", f, b);
}

int main(int argc, char **argv) {
  const char *pre = argc > 1 ? argv[1] : "AIOS";
  DIR *d = opendir("/sys/bus/acpi/devices");
  if (!d) {
    printf("/sys/bus/acpi/devices: %s\n", strerror(errno));
    return 1;
  }
  char *names[512];
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < 512)
    if (!strncmp(e->d_name, pre, strlen(pre)))
      names[n++] = strdup(e->d_name);
  closedir(d);
  qsort(names, n, sizeof *names, cmp);
  printf("%d devices\n", n);
  const char *files[] = {"path", "hid", "uid", "description", "status", "status", "modalias", "adr", "sun", "hrv"};
  for (int i = 0; i < n; i++) {
    char dir[256], p[512];
    snprintf(dir, sizeof dir, "/sys/bus/acpi/devices/%s", names[i]);
    printf("%s\n", names[i]);
    for (unsigned k = 0; k < sizeof files / sizeof *files; k++) {
      snprintf(p, sizeof p, "%s/%s", dir, files[k]);
      struct stat st;
      if (stat(p, &st) == 0)
        show(dir, files[k]);
    }
    snprintf(p, sizeof p, "/sys/bus/platform/devices/%s", names[i]);
    struct stat st;
    printf("  platform: %s\n", stat(p, &st) == 0 ? "yes" : strerror(errno));
  }
  return 0;
}
