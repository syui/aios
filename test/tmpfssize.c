// tmpfs の大きさと inode の上限 (mount の size、nr_blocks、nr_inodes と remount): Linux の shmem_sb_info と shmem_reconfigure。
// 出すだけ: test/ldiff.sh --root tmpfssize で手本の Linux とくらべる。自分のマウントの namespace の中で (root で)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/wait.h>
#include <unistd.h>

static char dir[] = "/tmp/tmpfssize.XXXXXX", page[4096];

static const char *e(long r) { return r < 0 ? strerror(errno) : "ok"; }

static void stat_line(const char *what) {
  struct statfs s;
  statfs(dir, &s);
  // inode の既定の上限は RAM の大きさで決まるので、使っている数だけ
  printf("%s: blocks %lu free %lu inodes %lu\n", what, (long)s.f_blocks, (long)s.f_bfree, (long)(s.f_files - s.f_ffree));
}

// 1 ページずつ、書けなくなるまで
static int fill(const char *name, int max) {
  char p[100];
  snprintf(p, sizeof p, "%s/%s", dir, name);
  int fd = open(p, O_CREAT | O_RDWR | O_APPEND, 0600), n = 0;
  if (fd < 0) return -errno;
  while (n < max && write(fd, page, sizeof page) == sizeof page) n++;
  int err = errno;
  close(fd);
  printf("%s: %d pages, then %s\n", name, n, n == max ? "the end" : strerror(err));
  return n;
}

static void again(const char *opt) { long r = mount(0, dir, 0, MS_REMOUNT, opt); printf("remount %s: %s\n", opt, e(r)); }

static void show(void) {
  char l[1000];
  FILE *f = fopen("/proc/self/mounts", "r");
  while (fgets(l, sizeof l, f))
    if (strstr(l, dir)) {
      // size= と nr_inodes= だけ (inode64 などは版でちがう)
      for (char *t = strtok(l, " ,\n"); t; t = strtok(0, " ,\n"))
        if (!strncmp(t, "size=", 5) || !strncmp(t, "nr_inodes=", 10)) printf(" %s", t);
    }
  printf("\n");
  fclose(f);
}

static void on(const char *opt) {
  long r = mount("t", dir, "tmpfs", 0, opt);
  printf("== %s: %s\n", opt, e(r));
}

int main(void) {
  char p[100], q[100];
  setvbuf(stdout, 0, _IONBF, 0);
  if (unshare(CLONE_NEWNS) || mount(0, "/", 0, MS_REC | MS_PRIVATE, 0) || !mkdtemp(dir)) return printf("setup: %s\n", strerror(errno)), 1;

  on("size=64k");
  stat_line("empty");
  fill("a", 100);
  stat_line("full");
  fill("b", 1);
  snprintf(p, sizeof p, "%s/a", dir);
  printf("truncate: %s\n", e(truncate(p, 4096 * 10)));
  stat_line("6 pages less");
  // 写しで: 上限をこえると SIGBUS
  snprintf(q, sizeof q, "%s/m", dir);
  int fd = open(q, O_CREAT | O_RDWR, 0600);
  printf("a hole of 100 pages: %s\n", e(ftruncate(fd, 409600)));
  stat_line("the hole");
  pid_t c = fork();
  if (!c) {
    char *m = mmap(0, 409600, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    for (int i = 0; i < 100; i++) m[i * 4096] = 1;
    _exit(0);
  }
  int st;
  waitpid(c, &st, 0);
  printf("writing through a mapping: %s\n", WIFSIGNALED(st) ? strsignal(WTERMSIG(st)) : "all written");
  stat_line("after it");
  close(fd);
  printf("unlink: %s\n", e(unlink(q)));
  stat_line("gone");
  again("size=16k");
  again("size=40k");
  fill("b", 100);
  again("size=128k");
  show();
  fill("b", 100);
  again("size=0");
  stat_line("no limit");
  again("size=1m");
  umount(dir);

  on("nr_blocks=3");
  show();
  fill("a", 10);
  umount(dir);

  on("size=1m,nr_inodes=5");
  show();
  stat_line("root");
  for (int i = 0; i < 6; i++) {
    snprintf(p, sizeof p, "%s/f%d", dir, i);
    int f = open(p, O_CREAT | O_RDWR, 0600);
    printf("file %d: %s\n", i, e(f));
    if (f >= 0) close(f);
  }
  snprintf(p, sizeof p, "%s/f0", dir);
  snprintf(q, sizeof q, "%s/l0", dir);
  printf("link: %s\n", e(link(p, q)));
  snprintf(q, sizeof q, "%s/f1", dir);
  printf("unlink: %s\n", e(unlink(q)));
  snprintf(q, sizeof q, "%s/l0", dir);
  printf("link: %s\n", e(link(p, q)));
  stat_line("with a link");
  snprintf(p, sizeof p, "%s/d", dir);
  printf("mkdir: %s\n", e(mkdir(p, 0700)));
  printf("unlink the link: %s\n", e(unlink(q)));
  printf("mkdir: %s\n", e(mkdir(p, 0700)));
  stat_line("full");
  again("nr_inodes=4");
  again("nr_inodes=6");
  show();
  again("nr_inodes=0");
  again("nr_inodes=9");
  umount(dir);

  on("size=0,nr_inodes=0");
  stat_line("no limits");
  fill("a", 200);
  umount(dir);
  on("size=x");
  on("size=5q");
  // memfd は、どの tmpfs の上限にも入らない
  on("size=4k");
  fd = memfd_create("x", 0);
  int n = 0;
  while (n < 50 && write(fd, page, 4096) == 4096) n++;
  printf("memfd: %d pages\n", n);
  umount(dir);
  rmdir(dir);
  return 0;
}
