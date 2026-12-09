// ext4 の FITRIM (fstrim(8)。Linux の fs/ext4/ioctl.c と mballoc.c の ext4_trim_fs): 空きブロックをディスクに
// 捨てさせて、捨てたバイト数を range.len に返す。しくじりの順 (root でない EPERM、範囲の EINVAL、さわれない EFAULT、
// ext4 でない ENOTTY) と、一度捨てたグループは、そこでブロックを放してコミットするまで捨てなおさない (WAS_TRIMMED:
// 2 度めは 0)。
// 捨てたバイト数はファイルシステムの大きさで変わるので、0 か、ブロックの倍数かだけを出す
//   fstrim DIR [TMPDIR]   DIR は ext4 のディレクトリ (Linux は /work、aios はホーム: ldiff の @home)
// root で。aios は test/ldiff.sh --root fstrim @home /tmp、Linux は test/linux-vm.sh rootexec
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int fd;

// FITRIM をして、答えと range.len の形を出す
static void trim(const char *what, uint64_t start, uint64_t len, uint64_t minlen) {
  struct fstrim_range r = {start, len, minlen};
  int rc = ioctl(fd, FITRIM, &r);
  if (rc < 0) {
    printf("%s: %s (len %s)\n", what, strerror(errno), r.len == len ? "kept" : "changed");
    return;
  }
  printf("%s: ok, trimmed %s\n", what, r.len == 0 ? "0" : r.len % 4096 == 0 ? "> 0 (blocks)" : "> 0 (not blocks)");
}

int main(int argc, char **argv) {
  const char *dir = argc > 1 ? argv[1] : "/work";
  const char *tmp = argc > 2 ? argv[2] : "/tmp";
  fd = open(dir, O_RDONLY | O_DIRECTORY);
  if (fd < 0) {
    printf("open %s: %s\n", dir, strerror(errno));
    return 1;
  }
  // root でなければ EPERM (範囲を見る前に)
  fflush(stdout);
  pid_t pid = fork();
  if (pid == 0) {
    if (setuid(65534) < 0)
      _exit(2);
    trim("nobody", 0, 1, 0);
    fflush(stdout);
    _exit(0);
  }
  waitpid(pid, NULL, 0);
  // さわれない range は EFAULT
  printf("bad pointer: %s\n", ioctl(fd, FITRIM, (void *)8) < 0 ? strerror(errno) : "ok");
  // 範囲のしくじり: ブロックより短い、終わりより先から、minlen がグループより大きい
  trim("len < block", 0, 100, 0);
  trim("start past end", 1ULL << 50, 4096, 0);
  trim("minlen > group", 0, ~0ULL, 1ULL << 40);
  // はじめのブロック 1 つ (first_data_block より先がない): 0 で ok
  trim("block 0 only", 0, 4096, 0);
  // みな捨てる。もう一度は、どのグループも捨てたあとなので 0
  sync();
  trim("all", 0, ~0ULL, 0);
  trim("all again", 0, ~0ULL, 0);
  // ブロックを放してコミットすると (sync)、そのグループはまた捨てる
  char path[512];
  snprintf(path, sizeof path, "%s/fstrim.tmp", dir);
  int f = open(path, O_CREAT | O_TRUNC | O_WRONLY, 0600);
  static char buf[1 << 20];
  memset(buf, 0x5a, sizeof buf);
  if (f < 0 || write(f, buf, sizeof buf) != (ssize_t)sizeof buf || fsync(f) < 0)
    printf("write %s: %s\n", path, strerror(errno));
  close(f);
  sync();
  trim("after write", 0, ~0ULL, 0);
  unlink(path);
  sync();
  trim("after unlink", 0, ~0ULL, 0);
  trim("after unlink again", 0, ~0ULL, 0);
  // ふつうのファイルの fd でもよい (ext4 の ioctl)
  f = open(path, O_CREAT | O_RDWR, 0600);
  int sv = fd;
  fd = f;
  trim("on a file", 0, ~0ULL, 0);
  fd = sv;
  close(f);
  unlink(path);
  // ext4 でないもの (tmpfs) は ENOTTY
  int t = open(tmp, O_RDONLY | O_DIRECTORY);
  struct fstrim_range r = {0, ~0ULL, 0};
  printf("tmpfs: %s\n", ioctl(t, FITRIM, &r) < 0 ? strerror(errno) : "ok");
  return 0;
}
