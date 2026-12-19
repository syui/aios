// /proc/sys、sysfs、cgroup への分けた書きこみ: writev は入れ物みなで 1 つの値 (Linux の write_iter: proc_sys_write、
// kernfs_fop_write_iter)。write だけのもの (/proc/PID/comm、oom_score_adj) は入れ物ごと。2 つめの write は、数なら何も
// しないで受けとり、文字列ならその位置から (sysctl_writes_strict の 1)。root で。終わりに kernwrite: N failed
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <sys/utsname.h>
#include <unistd.h>

static int fails;

// path を開きなおして、はじめの 1 行が want か
static void is(const char *what, const char *path, long n, long count, const char *want) {
  char b[128] = "";
  int fd = open(path, O_RDONLY);
  long k = read(fd, b, sizeof b - 1);
  b[k > 0 ? strcspn(b, "\n") : 0] = 0;
  close(fd);
  int ok = n == count && !strcmp(b, want);
  if (!ok) fails++;
  printf("%s %s: %ld \"%s\"", ok ? "ok  " : "FAIL", what, n, b);
  if (!ok) printf(" (want %ld \"%s\")", count, want);
  printf("\n");
}

static long wv(int fd, const char *a, const char *b, long off) {
  struct iovec v[3] = {{(void *)a, strlen(a)}, {(void *)"", 0}, {(void *)b, strlen(b)}};
  long n = off < 0 ? writev(fd, v, 3) : pwritev(fd, v, 3, off);
  return n < 0 ? -errno : n;
}

static long w(int fd, const char *a) {
  long n = write(fd, a, strlen(a));
  return n < 0 ? -errno : n;
}

int main(void) {
  struct utsname u;
  const char *host = "/proc/sys/kernel/hostname", *num = "/proc/sys/vm/swappiness", *ra = "/sys/block/vda/queue/read_ahead_kb";
  char old[16] = "";
  if (geteuid()) return printf("kernwrite: needs root\n"), 1;
  uname(&u);
  int fd = open(host, O_RDWR);
  is("hostname writev", host, wv(fd, "ab", "cd\n", -1), 5, "abcd");
  is("hostname then a newline", host, w(fd, "\n"), 1, "abcd");
  close(fd), fd = open(host, O_RDWR);
  is("hostname first half", host, w(fd, "ho"), 2, "ho");
  is("hostname second half", host, w(fd, "st2\n"), 4, "host2");
  is("hostname past the end", host, w(fd, "x"), 1, "host2");
  is("hostname far past the end", host, pwrite(fd, "y", 1, 40), 1, "host2");
  is("hostname pwritev at 0", host, wv(fd, "p", "q", 0), 2, "pq");
  is("hostname pwritev at 1", host, wv(fd, "r", "s", 1), 2, "prs");
  close(fd);
  sethostname(u.nodename, strlen(u.nodename));

  fd = open(num, O_RDWR);
  read(fd, old, sizeof old - 1), lseek(fd, 0, SEEK_SET);
  is("number writev", num, wv(fd, "6", "1\n", -1), 3, "61");
  close(fd), fd = open(num, O_RDWR);
  is("number write", num, w(fd, "5"), 1, "5");
  is("number again without seek", num, w(fd, "7\n"), 2, "5");
  is("number pwrite at 1", num, pwrite(fd, "9", 1, 1), 1, "5");
  is("number not a number, at 1", num, pwrite(fd, "z", 1, 1), 1, "5");
  is("number pwritev at 0", num, wv(fd, "1", "2", 0), 2, "12");
  lseek(fd, 0, SEEK_SET);
  is("number not a number", num, wv(fd, "z", "1", -1), -EINVAL, "12");
  pwrite(fd, old, strlen(old), 0);
  close(fd);

  if ((fd = open(ra, O_RDWR)) >= 0) {
    memset(old, 0, sizeof old), read(fd, old, sizeof old - 1), lseek(fd, 0, SEEK_SET);
    is("sysfs writev", ra, wv(fd, "6", "4\n", -1), 3, "64");
    is("sysfs again without seek", ra, w(fd, "32\n"), 3, "32");
    is("sysfs pwritev", ra, wv(fd, "1", "6\n", 1), 3, "16");
    pwrite(fd, old, strlen(old), 0);
    close(fd);
  }

  char cg[] = "/tmp/kernwrite.XXXXXX", p[64];
  if (mkdtemp(cg) && !mount("none", cg, "cgroup2", 0, 0)) {
    snprintf(p, sizeof p, "%s/kernwrite", cg), mkdir(p, 0755);
    snprintf(p, sizeof p, "%s/kernwrite/cgroup.max.depth", cg), fd = open(p, O_RDWR);
    is("cgroup writev", p, wv(fd, "1", "2\n", -1), 3, "12");
    is("cgroup again without seek", p, w(fd, "3\n"), 2, "3");
    is("cgroup pwritev", p, wv(fd, "4", "5\n", 2), 3, "45");
    close(fd);
    snprintf(p, sizeof p, "%s/kernwrite", cg), rmdir(p);
    umount2(cg, MNT_DETACH);
  } else printf("no cgroup2 (errno %d)\n", errno);
  rmdir(cg);

  fd = open("/proc/self/comm", O_RDWR);
  is("comm writev is a write each", "/proc/self/comm", wv(fd, "ab", "cd", -1), 4, "cd");
  close(fd), fd = open("/proc/self/oom_score_adj", O_RDWR);
  is("oom_score_adj writev is a write each", "/proc/self/oom_score_adj", wv(fd, "1", "2\n", -1), 3, "2");
  close(fd);
  printf("kernwrite: %d failed\n", fails);
  return fails;
}
