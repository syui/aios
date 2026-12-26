// ユーザーの namespace の中で proc や sysfs を新しくマウントできるのは、いまのマウントの namespace に、上に何もかぶさっていない同じ
// ものが見えているときだけ (Linux の mount_too_revealing)。でないと、コンテナが /proc の上にかぶせてかくしたもの、読むだけにした
// ものが、マウントしなおすだけで見え、書けてしまう。自分の PID、NET、cgroup の namespace を持たない人は、proc、sysfs、cgroup2 を
// マウントできない (mount_capable)。root で
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define P "/tmp/revealing"

static int fails;

// マウントの namespace を作って prep をし、そこから uid 0 のままのユーザーの namespace (と PID、NET) の中で fs をマウントした errno
static int own = CLONE_NEWPID | CLONE_NEWNET | CLONE_NEWCGROUP;
static int inner(int (*prep)(void), const char *fs, unsigned long flags, const char *o) {
  pid_t c = fork();
  if (!c) {
    if (unshare(CLONE_NEWNS) || mount("none", "/", 0, MS_REC | MS_PRIVATE, 0)) _exit(200);
    if (prep && prep()) _exit(201);
    if (unshare(CLONE_NEWUSER | CLONE_NEWNS | own)) _exit(202);
    int fd = open("/proc/self/uid_map", O_WRONLY);
    if (fd >= 0 && write(fd, "0 0 1\n", 6) != 6) _exit(203);
    if (fd >= 0) close(fd);
    pid_t d = fork();
    if (!d) _exit(mount(fs, P, fs, flags, o) ? errno : 0);
    int st = 0;
    waitpid(d, &st, 0);
    _exit(WIFEXITED(st) ? WEXITSTATUS(st) : 204);
  }
  int st = 0;
  waitpid(c, &st, 0);
  return WIFEXITED(st) ? WEXITSTATUS(st) : 205;
}

static int over_dir(void) {
  return mount("none", "/proc/sys", "tmpfs", 0, 0);
}
static int over_file(void) {
  return mount("/dev/null", "/proc/uptime", 0, MS_BIND, 0);
}
static int read_only(void) {
  return mount("none", "/proc", 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0);
}
static int ro_sys(void) {
  return mount("/proc/sys", "/proc/sys", 0, MS_BIND, 0) || mount("none", "/proc/sys", 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0);
}
// 重ねてあれば、みな外す
static int off(const char *p) {
  int n = 0;
  while (!umount2(p, MNT_DETACH)) n++;
  return n == 0;
}
static int gone(void) {
  return off("/proc");
}
static int part(void) {
  return mkdir("/tmp/revealing-part", 0755) && errno != EEXIST ? 1 : mount("/proc/self", "/tmp/revealing-part", 0, MS_BIND, 0) || off("/proc");
}
static int another(void) {
  return (mkdir("/tmp/revealing-part", 0755) && errno != EEXIST) || mount("proc", "/tmp/revealing-part", "proc", 0, 0) || over_dir();
}
static int sys_over(void) {
  return mount("none", "/sys/class", "tmpfs", 0, 0);
}
// マウントするためのディレクトリにかぶせても、何もかくれない
static int sys_point(void) {
  return mount("none", "/sys/fs/cgroup", "tmpfs", 0, 0);
}
// いま空なだけのディレクトリなら、かくしている (あとで中身ができる)
static int sys_empty(void) {
  static const char *const at[] = {"/sys/class", "/sys/bus", "/sys/kernel", "/sys/fs"};
  for (int i = 0; i < 4; i++) {
    DIR *d = opendir(at[i]);
    for (struct dirent *e; d && (e = readdir(d));) {
      char p[400];
      struct stat st;
      snprintf(p, sizeof p, "%s/%s", at[i], e->d_name);
      if (e->d_name[0] == '.' || lstat(p, &st) || (st.st_mode & 07777) != 0755 || !S_ISDIR(st.st_mode)) continue;
      DIR *q = opendir(p);
      int n = 0;
      while (q && readdir(q)) n++;
      if (q) closedir(q);
      if (n == 2) return mount("none", p, "tmpfs", 0, 0);
    }
    if (d) closedir(d);
  }
  return sys_over();
}
static int sys_gone(void) {
  return off("/sys");
}

static void ck(const char *what, int (*prep)(void), const char *fs, unsigned long flags, const char *o, int want) {
  int e = inner(prep, fs, flags, o);
  int ok = e == want;
  fails += !ok;
  printf("  %s %s: %s", ok ? "ok  " : "FAIL", what, e >= 200 ? "setup" : strerror(e));
  if (!ok) printf(" (%d, want %s)", e, strerror(want));
  printf("\n");
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  mkdir(P, 0755);
  ck("/proc is as it was", 0, "proc", 0, 0, 0);
  ck("/proc/sys covered", over_dir, "proc", 0, 0, EPERM);
  ck("/proc/uptime covered", over_file, "proc", 0, 0, EPERM);
  ck("/proc/sys made read-only", ro_sys, "proc", 0, 0, EPERM);
  ck("/proc made read-only", read_only, "proc", 0, 0, EPERM);
  ck("/proc made read-only, mounted read-only", read_only, "proc", MS_RDONLY, 0, 0);
  ck("no /proc", gone, "proc", 0, 0, EPERM);
  ck("only a part of /proc", part, "proc", 0, 0, EPERM);
  ck("/proc covered, but another one is not", another, "proc", 0, 0, 0);
  ck("covered, with subset=pid", over_dir, "proc", 0, "subset=pid", 0);
  ck("no /proc, with subset=pid", gone, "proc", 0, "subset=pid", 0);
  ck("/sys is as it was", 0, "sysfs", 0, 0, 0);
  ck("/sys/class covered", sys_over, "sysfs", 0, 0, EPERM);
  ck("/sys/fs/cgroup covered", sys_point, "sysfs", 0, 0, 0);
  ck("an empty directory of /sys covered", sys_empty, "sysfs", 0, 0, EPERM);
  ck("no /sys", sys_gone, "sysfs", 0, 0, EPERM);
  ck("tmpfs is always fine", over_dir, "tmpfs", 0, 0, 0);
  ck("cgroup2", 0, "cgroup2", 0, 0, 0);
  own = 0;
  ck("proc, without a PID namespace of its own", 0, "proc", 0, 0, EPERM);
  ck("sysfs, without a network namespace of its own", 0, "sysfs", 0, 0, EPERM);
  ck("cgroup2, without a cgroup namespace of its own", 0, "cgroup2", 0, 0, EPERM);
  ck("tmpfs is still fine", 0, "tmpfs", 0, 0, 0);
  rmdir(P);
  rmdir("/tmp/revealing-part");
  printf("revealing: %d failed\n", fails);
  return fails != 0;
}
