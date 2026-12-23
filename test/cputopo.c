// /sys/devices/system/cpu/cpuN/topology が Linux と同じか: ファイルの名前と中身をそのまま出す (test/ldiff.sh cputopo。手本は
// LINUX_SMP で同じ数の CPU に。x86_64 は、同じ QEMU の -smp で起こした Linux と出力をくらべる)。おしまいに、つじつまを見る:
// どの CPU も自分の組にいて、コア ⊂ パッケージで、組の仲間から見ても同じ組で、同じコアなら core_id とパッケージが同じ
#include <dirent.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int byname(const void *a, const void *b) { return strcmp(*(char **)a, *(char **)b); }

static int get(int cpu, const char *name, char *buf, int n) {
  char path[256];
  sprintf(path, "/sys/devices/system/cpu/cpu%d/topology/%s", cpu, name);
  int fd = open(path, O_RDONLY);
  ssize_t r = fd < 0 ? -1 : read(fd, buf, n - 1);
  close(fd);
  buf[r > 0 ? r : 0] = 0;
  return r > 0 ? 0 : -1;
}

static unsigned long mask(int cpu, const char *name) {
  char b[256];
  return get(cpu, name, b, sizeof b) ? 0 : strtoul(b, 0, 16);
}

static long id(int cpu, const char *name) {
  char b[256];
  return get(cpu, name, b, sizeof b) ? -99 : atol(b);
}

static int sane(int cpus) {
  int bad = 0;
  for (int c = 0; c < cpus; c++) {
    unsigned long core = mask(c, "core_cpus"), pkg = mask(c, "package_cpus");
    if (!(core >> c & 1) || core & ~pkg || core != mask(c, "thread_siblings") || pkg != mask(c, "core_siblings"))
      bad++, printf("  cpu%d: core %lx package %lx\n", c, core, pkg);
    for (int o = 0; o < cpus; o++) {
      int same = id(c, "core_id") == id(o, "core_id") && id(c, "physical_package_id") == id(o, "physical_package_id");
      if ((pkg >> o & 1 && mask(o, "package_cpus") != pkg) || (core >> o & 1 && (mask(o, "core_cpus") != core || !same)))
        bad++, printf("  cpu%d and cpu%d do not agree\n", c, o);
    }
  }
  return bad;
}

int main(void) {
  int cpus = 0;
  for (int cpu = 0; cpu < 64; cpu++) {
    char dir[96], *names[64];
    int n = 0;
    sprintf(dir, "/sys/devices/system/cpu/cpu%d/topology", cpu);
    DIR *d = opendir(dir);
    if (!d) {
      break;
    }
    cpus++;
    for (struct dirent *e; (e = readdir(d)) && n < 64;)
      if (e->d_name[0] != '.')
        names[n++] = strdup(e->d_name);
    closedir(d);
    qsort(names, n, sizeof *names, byname);
    for (int i = 0; i < n; i++) {
      char buf[256];
      printf("cpu%d/%s %s", cpu, names[i], get(cpu, names[i], buf, sizeof buf) ? "?\n" : buf);
    }
  }
  if (!cpus)
    printf("no topology\n");
  return cpus ? sane(cpus) : 1;
}
