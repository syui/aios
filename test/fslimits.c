// ファイルシステムの端の値 (Linux と同じ答え)。引数は ext4 のディレクトリ。root なら tmpfs の深い木と /dev/fuse も:
//   - 大きさの上限 (s_maxbytes) から先への pwrite、write、ftruncate、fallocate は EFBIG、lseek は EINVAL。またぐ書きこみは上限まで
//   - 穴だらけの 8 TiB のファイルの posix_fadvise DONTNEED は、すぐに返る
//   - FIFO を開くのを待っているあいだにシグナルで EINTR になったら、口の数はもとのまま (相手のいない O_WRONLY | O_NONBLOCK は ENXIO)
//   - 深いディレクトリの rename と umount (前はカーネルのスタックがあふれた)
//   - /dev/fuse への、長さだけ大きな writev
#define _GNU_SOURCE
#include <dirent.h>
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
#include <sys/time.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int bad;
#define CHECK(x, ...) do { if (!(x)) { bad++; printf("FAIL %d: ", __LINE__); printf(__VA_ARGS__); printf(" (errno %d)\n", errno); fflush(stdout); } } while (0)

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static void on_alarm(int s) { (void)s; }

static void limits(void) {
  struct statfs s;
  int fd = open("fslimits.tmp", O_RDWR | O_CREAT | O_TRUNC, 0600);
  CHECK(fd >= 0 && !fstatfs(fd, &s), "open");
  if (s.f_type == 0xEF53 && s.f_bsize == 4096) {
    off_t max = (off_t)0xffffffff * 4096; // huge_file のある ext4
    char b[8192];
    memset(b, 'm', sizeof b);
    errno = 0;
    CHECK(pwrite(fd, b, 1, max) < 0 && errno == EFBIG, "pwrite at the limit");
    errno = 0;
    CHECK(pwrite(fd, b, 1, max + (1l << 33)) < 0 && errno == EFBIG, "pwrite past the limit");
    errno = 0;
    CHECK(lseek(fd, max + 1, SEEK_SET) < 0 && errno == EINVAL, "lseek past the limit");
    CHECK(lseek(fd, max, SEEK_SET) == max, "lseek to the limit");
    errno = 0;
    CHECK(write(fd, b, 1) < 0 && errno == EFBIG, "write at the limit");
    errno = 0;
    CHECK(ftruncate(fd, max + 1) < 0 && errno == EFBIG, "ftruncate past the limit");
    errno = 0;
    CHECK(truncate("fslimits.tmp", max + 1) < 0 && errno == EFBIG, "truncate past the limit");
    errno = 0;
    CHECK(fallocate(fd, 0, max, 4096) < 0 && errno == EFBIG, "fallocate at the limit");
    struct stat st;
    CHECK(!fstat(fd, &st) && !st.st_size, "size %ld", (long)st.st_size);
    CHECK(pwrite(fd, b, 8192, max - 4096) == 4096, "pwrite across the limit");
    CHECK(!fstat(fd, &st) && st.st_size == max, "size %ld", (long)st.st_size);
    CHECK(pread(fd, b, 8192, max - 4096) == 4096 && b[0] == 'm' && b[4095] == 'm', "pread at the limit");
    // ブロックの番号の下の 32 ビットが同じところに書かれていない
    CHECK(pread(fd, b, 1, 0) == 1 && !b[0], "block 0");
    CHECK(!ftruncate(fd, 0), "ftruncate");
  }
  // 穴だらけ
  CHECK(!ftruncate(fd, 8l << 40), "ftruncate 8 TiB");
  CHECK(pwrite(fd, "x", 1, (8l << 40) - 1) == 1 && pwrite(fd, "y", 1, 1l << 40) == 1, "pwrite");
  fsync(fd);
  double t = now();
  CHECK(!posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED), "fadvise");
  t = now() - t;
  CHECK(t < 1, "fadvise took %.1f s", t);
  char c = 0;
  CHECK(pread(fd, &c, 1, 1l << 40) == 1 && c == 'y', "pread");
  close(fd);
  unlink("fslimits.tmp");
}

static void fifo(void) {
  unlink("fslimits.fifo");
  CHECK(!mkfifo("fslimits.fifo", 0600), "mkfifo");
  struct sigaction a = { .sa_handler = on_alarm };
  sigaction(SIGALRM, &a, 0);
  for (int k = 0; k < 2; k++) {
    struct itimerval it = { .it_value = { 0, 100000 } };
    setitimer(ITIMER_REAL, &it, 0);
    errno = 0;
    CHECK(open("fslimits.fifo", k ? O_WRONLY : O_RDONLY) < 0 && errno == EINTR, "open interrupted");
    errno = 0;
    CHECK(open("fslimits.fifo", O_WRONLY | O_NONBLOCK) < 0 && errno == ENXIO, "open without a reader");
    // 書く口ののこりもない: 読む口だけで開くと、終わり (0) が見える
    int fd = open("fslimits.fifo", O_RDONLY | O_NONBLOCK);
    char b;
    CHECK(read(fd, &b, 1) == 0, "read without a writer");
    close(fd);
  }
  unlink("fslimits.fifo");
}

static void deep(void) {
  if (unshare(CLONE_NEWNS) || mount("none", "/", 0, MS_REC | MS_PRIVATE, 0)) return;
  char at[] = "/tmp/fslimits.XXXXXX";
  CHECK(mkdtemp(at) != 0, "mkdtemp");
  if (mount("t", at, "tmpfs", 0, 0)) return perror("mount"), (void)rmdir(at);
  CHECK(!chdir(at) && !mkdir("a", 0755) && !mkdir("b", 0755) && !chdir("a"), "mkdir");
  int n = 0;
  for (; n < 3000; n++)
    if (mkdir("d", 0755) || chdir("d")) break;
  CHECK(n == 3000, "%d deep", n);
  CHECK(!chdir(at), "chdir");
  CHECK(!rename("a", "b/a"), "rename a deep directory");
  CHECK(!renameat2(AT_FDCWD, "b/a", AT_FDCWD, "b/c", RENAME_NOREPLACE), "rename it again");
  CHECK(!chdir("/"), "chdir");
  CHECK(!umount(at), "umount");
  rmdir(at);
}

static void fusedev(void) {
  int fd = open("/dev/fuse", O_RDWR | O_CLOEXEC);
  if (fd < 0) return;
  char at[] = "/tmp/fslimits.XXXXXX", opt[100];
  CHECK(mkdtemp(at) != 0, "mkdtemp");
  sprintf(opt, "fd=%d,rootmode=40000,user_id=0,group_id=0", fd);
  if (!mount("f", at, "fuse", 0, opt)) {
    unsigned head[4] = { 16, 0, 1, 0 };
    char *big = mmap(0, 1ul << 30, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    struct iovec v[9] = { { head, 16 } };
    for (int i = 1; i < 9; i++) v[i] = (struct iovec){ big, 1ul << 30 };
    // マウントの INIT を読んでおく (答えはしない)
    char init[65536];
    CHECK(read(fd, init, sizeof init) > 0, "read INIT");
    errno = 0;
    CHECK(writev(fd, v, 9) < 0 && errno == EINVAL, "writev of 8 GiB with a header of 16 bytes");
    // fusectl のファイルの、終わりより先からの読み (Linux は位置がないので ESPIPE、aios は 0)
    char ctl[] = "/tmp/fslimits.XXXXXX", b[8];
    if (mkdtemp(ctl) && !mount("c", ctl, "fusectl", 0, 0)) {
      DIR *d = opendir(ctl);
      for (struct dirent *e; d && (e = readdir(d));) {
        char f[600];
        snprintf(f, sizeof f, "%s/%s/max_background", ctl, e->d_name);
        int k = e->d_name[0] == '.' ? -1 : open(f, O_RDONLY);
        if (k < 0) continue;
        ssize_t n = pread(k, b, 8, 1000);
        CHECK(n == 0 || (n < 0 && errno == ESPIPE), "pread of fusectl past its end");
        close(k);
      }
      if (d) closedir(d);
      umount2(ctl, MNT_DETACH);
    }
    rmdir(ctl);
    umount2(at, MNT_DETACH);
  }
  close(fd);
  rmdir(at);
}

int main(int c, char **v) {
  if (c < 2 || chdir(v[1])) return printf("usage: fslimits DIR\n"), 2;
  limits();
  fifo();
  if (!geteuid()) {
    deep();
    fusedev();
  }
  printf("%s\n", bad ? "FAIL" : "ok");
  return bad != 0;
}
