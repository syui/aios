// aibox の部屋 (user/src/lib/room.rs) の中から、外に出ようとするテスト。どれもできないのが正しい (aibox-room.py が部屋の中で動かす)
//   room HOSTPID HOSTFILE   HOSTPID は外で動いているプロセス、HOSTFILE は外にだけあるファイル
// 部屋の中では uid 0 で、capability もみな持って見える。それでも、外のマウント、プロセス、カーネルには手がとどかない
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/ptrace.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <unistd.h>

static int fails;
#define CHECK(name, cond)                                \
  do {                                                   \
    if (cond)                                            \
      printf("ok %s\n", name);                           \
    else {                                               \
      printf("FAIL %s (errno %d)\n", name, errno);       \
      fails++;                                           \
    }                                                    \
  } while (0)
// 「できない」: 返り値が負で、errno が e
#define NO(name, call, e) do { errno = 0; long r_ = (long)(call); CHECK(name, r_ < 0 && errno == (e)); } while (0)

static int reads(const char *p) {
  char b[16];
  int fd = open(p, O_RDONLY), n = fd < 0 ? -1 : (int)read(fd, b, sizeof b);
  if (fd >= 0)
    close(fd);
  return n;
}

int main(int c, char **v) {
  if (c != 3)
    return 2;
  int host = atoi(v[1]);
  const char *file = v[2];
  char p[256];

  CHECK("root inside", getuid() == 0 && geteuid() == 0);

  // 外のファイル
  NO("the host's file", access(file, F_OK), ENOENT);
  snprintf(p, sizeof p, "/proc/1/root%s", file);
  CHECK("through pid 1's root", access(p, F_OK) < 0);
  snprintf(p, sizeof p, "/../../../../..%s", file);
  NO("up from /", access(p, F_OK), ENOENT);
  // chroot で / をずらして、cwd から上へ (昔からある逃げかた)
  mkdir("/tmp/esc", 0755);
  if (fork() == 0) {
    int up = open("/", O_RDONLY | O_DIRECTORY);
    if (chroot("/tmp/esc") || fchdir(up))
      _exit(0);
    for (int i = 0; i < 64; i++)
      if (chdir(".."))
        _exit(0);
    _exit(access(file + 1, F_OK) == 0);
  }
  int st = 0;
  wait(&st);
  CHECK("chroot and ..", st == 0);

  // 部屋の 1 番が持っている外の口 (run と lock)
  int open1 = 0;
  for (int i = 0; i < 64; i++) {
    snprintf(p, sizeof p, "/proc/1/fd/%d", i);
    int fd = open(p, O_RDWR);
    open1 += fd >= 0;
    if (fd >= 0)
      close(fd);
  }
  CHECK("pid 1's files", open1 == 0);
  // 自分が、外の口を受けついでいない (標準入出力だけ)
  int extra = 0;
  for (int i = 3; i < 1024; i++)
    extra += fcntl(i, F_GETFD) >= 0;
  CHECK("no inherited files", extra == 0);
  CHECK("pid 1's memory", open("/proc/1/mem", O_RDWR) < 0);

  // 外のプロセス
  NO("signal a host process", kill(host, 0), ESRCH);
  snprintf(p, sizeof p, "/proc/%d", host);
  CHECK("see a host process", access(p, F_OK) < 0);
  NO("ptrace", ptrace(PTRACE_ATTACH, 1, 0, 0), EPERM);

  // マウント (古い口も、新しい口も)
  NO("mount", mount("t", "/mnt", "tmpfs", 0, 0), EPERM);
  NO("umount", umount2("/proc/kmsg", MNT_DETACH), EPERM);
  NO("pivot_root", syscall(SYS_pivot_root, "/", "/tmp"), EPERM);
  NO("fsopen", syscall(430, "tmpfs", 0), EPERM);
  NO("open_tree", syscall(428, AT_FDCWD, "/", 1), EPERM);
  NO("move_mount", syscall(429, AT_FDCWD, "/tmp", AT_FDCWD, "/proc/ai", 0), EPERM);
  NO("mount_setattr", syscall(442, AT_FDCWD, "/", 0, 0, 0), EPERM);
  // 自分で namespace を作っても、マウントはできない
  if (fork() == 0)
    _exit(unshare(CLONE_NEWUSER | CLONE_NEWNS) == 0 && mount("t", "/tmp", "tmpfs", 0, 0) == 0);
  wait(&st);
  CHECK("mount in a namespace of its own", st == 0);
  int ns = open("/proc/self/ns/user", O_RDONLY);
  NO("setns", setns(ns, 0), EPERM);

  // 装置とカーネル
  NO("make a disk device", mknod("/tmp/disk", S_IFBLK | 0600, makedev(254, 0)), EPERM);
  NO("reboot", syscall(SYS_reboot, 0xfee1dead, 672274793, 0, 0), EPERM);
  NO("load a module", syscall(SYS_init_module, 0, 0, ""), EPERM);
  NO("bpf", syscall(SYS_bpf, 0, 0, 0), EPERM);
  NO("the kernel log (syslog)", syscall(SYS_syslog, 3, p, sizeof p), EPERM);
  NO("file handles", syscall(SYS_open_by_handle_at, AT_FDCWD, p, 0), EPERM);
  NO("set the clock", syscall(SYS_clock_settime, 0, 0), EPERM);
  const char *quiet[] = {"/proc/kmsg", "/proc/threads", "/proc/strace", "/proc/sysstat", "/proc/bkl"};
  for (int i = 0; i < 5; i++)
    CHECK(quiet[i], reads(quiet[i]) <= 0);
  DIR *d = opendir("/proc/ai");
  int n = 0;
  while (d && readdir(d))
    n++;
  CHECK("/proc/ai", n <= 2);
  CHECK("write a kernel setting", open("/proc/sys/kernel/printk", O_WRONLY) < 0);
  CHECK("sysrq", open("/proc/sysrq-trigger", O_WRONLY) < 0);
  CHECK("host devices", access("/dev/input", F_OK) && access("/dev/dri", F_OK) && access("/dev/snd", F_OK) && access("/dev/vda", F_OK) && access("/dev/mem", F_OK));

  // 部屋だけの端末の組 (devpts): 番号は 0 から。作れて、名前を変えたり、番号だけで外の端末を開いたりはできない
  int m = open("/dev/ptmx", O_RDWR | O_NOCTTY), num = -1, zero = 0;
  char b[8] = {0};
  CHECK("a new terminal", m >= 0 && ioctl(m, TIOCGPTN, &num) == 0 && ioctl(m, TIOCSPTLCK, &zero) == 0 && num == (isatty(0) ? 1 : 0));
  snprintf(p, sizeof p, "/dev/pts/%d", num);
  int t = open(p, O_RDWR | O_NOCTTY);
  CHECK("it works", write(m, "hi\n", 3) == 3 && read(t, b, sizeof b) == 3 && !strcmp(b, "hi\n"));
  d = opendir("/dev/pts");
  n = 0;
  while (d && readdir(d))
    n++;
  CHECK("only the room's own in /dev/pts", n == 2 + 1 + num + 1);
  NO("rename a terminal", rename(p, "/dev/pts/9"), EACCES);
  NO("make a terminal by number", mknod("/tmp/pts", S_IFCHR | 0600, makedev(136, 0)), EPERM);
  close(t), close(m);
  NO("gone when closed", access(p, F_OK), ENOENT);

  // 端末: 外のものに字を入れる口は、どちらにしても通らない
  if (isatty(0)) {
    char x = 'x';
    CHECK("type into the terminal (TIOCSTI)", ioctl(0, TIOCSTI, &x) < 0);
    CHECK("its own terminal", getsid(0) > 0 && tcgetpgrp(0) > 0);
  }
  printf("room: %d failed\n", fails);
  return fails != 0;
}
