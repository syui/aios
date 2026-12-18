// 書くために O_TRUNC で開く (シェルの > と同じ) のが、ふつうのファイルでない (切りつめても大きさの変わらない) ところでも
// Linux と同じか: /proc の PID のファイルと sysctl、sysfs、cgroup2 のファイル、tmpfs のふつうのファイル。Linux の do_open の
// handle_truncate は ATTR_SIZE | ATTR_MTIME | ATTR_CTIME で notify_change し、setattr を持たないファイルシステム
// (proc、kernfs の cgroup、fusectl など) は simple_setattr などで 0 を返すので、開ける
// root で動かす (test/ldiff.sh --root opentrunc)。終わりの番号は開けなかった数
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>

static int bad;

// 開いて、書けるものは前の値を書きもどす
static void try(const char *what, const char *path, int writeback) {
  char old[256] = {0};
  if (writeback) {
    int r = open(path, O_RDONLY);
    if (r >= 0) {
      ssize_t n = read(r, old, sizeof old - 1);
      old[n > 0 ? n : 0] = 0;
      close(r);
    }
  }
  int fd = open(path, O_WRONLY | O_TRUNC);
  if (fd < 0) {
    printf("%-36s %s\n", what, strerror(errno));
    bad++;
    return;
  }
  if (writeback && old[0]) {
    ssize_t n = write(fd, old, strlen(old));
    printf("%-36s open ok, write back %s\n", what, n == (ssize_t)strlen(old) ? "ok" : strerror(errno));
  } else
    printf("%-36s open ok\n", what);
  close(fd);
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  if (getuid() != 0) {
    puts("run as root (test/ldiff.sh --root opentrunc)");
    return 2;
  }
  try("/proc/self/comm", "/proc/self/comm", 1);
  try("/proc/self/oom_score_adj", "/proc/self/oom_score_adj", 1);
  try("/proc/sys/kernel/hostname", "/proc/sys/kernel/hostname", 1);
  try("/proc/sys/kernel/domainname", "/proc/sys/kernel/domainname", 1);

  // sysfs (kernfs): シェルの echo N > /sys/... と同じ
  try("/sys/block/vda/queue/read_ahead_kb", "/sys/block/vda/queue/read_ahead_kb", 1);
  try("/sys/block/vda/queue/nomerges", "/sys/block/vda/queue/nomerges", 1);

  mkdir("/tmp/otc", 0755);
  if (mount("cgroup2", "/tmp/otc", "cgroup2", 0, 0) == 0) {
    mkdir("/tmp/otc/x", 0755);
    try("cgroup.max.depth", "/tmp/otc/x/cgroup.max.depth", 1);
    try("cgroup.freeze", "/tmp/otc/x/cgroup.freeze", 1);
    try("cgroup.subtree_control", "/tmp/otc/x/cgroup.subtree_control", 0);
    rmdir("/tmp/otc/x");
    umount("/tmp/otc");
  } else
    printf("mount cgroup2: %s\n", strerror(errno));
  rmdir("/tmp/otc");

  // tmpfs のふつうのファイル (切りつめて、時刻もいまに)
  mkdir("/tmp/ott", 0755);
  if (mount("tmpfs", "/tmp/ott", "tmpfs", 0, 0) == 0) {
    int f = open("/tmp/ott/f", O_CREAT | O_WRONLY, 0644);
    if (f >= 0) {
      if (write(f, "abc", 3) != 3)
        bad++;
      close(f);
    }
    try("tmpfs file", "/tmp/ott/f", 0);
    struct stat st;
    printf("%-36s size %lld\n", "tmpfs file after", stat("/tmp/ott/f", &st) ? -1LL : (long long)st.st_size);
    umount("/tmp/ott");
  } else
    printf("mount tmpfs: %s\n", strerror(errno));
  rmdir("/tmp/ott");
  return bad;
}
