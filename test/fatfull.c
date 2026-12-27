// vfat で、しくじった操作や名前を変えることがデータをなくさないか (Linux と同じ答え)。16 MiB までの FAT の像 (FAT12、FAT16 と、
// クラスタの少ない FAT32) を作ってマウントする (root で)。引数はブロック装置 (中身は消える。test/badfat.py が区画で動かす) か、像を置くディレクトリ (loop で):
//   - 開いたまま消したファイルは読み書きでき、ほかのファイルを作っても混ざらない。閉じればクラスタが返る
//   - 名前を変えても、開いた口と inode の番号はそのまま。もうあるものへの rename は置きかえ。自分の中へは EINVAL
//   - 大文字と小文字だけがちがう名前への rename
//   - 終わりの先への書きこみと ftruncate の伸ばしは 0
//   - いっぱいなら、書けた分だけを返し、だめだった mkdir はクラスタをのこさず、だめだった rename は古い名前をなくさない
//   - 外してマウントしなおしても、中身はみな同じ
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/loop.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#include "mapmix.h"

static int bad;
#define CHECK(x, ...) do { if (!(x)) { bad++; printf("FAIL %d: ", __LINE__); printf(__VA_ARGS__); printf(" (errno %d)\n", errno); fflush(stdout); } } while (0)

#define SPC 4
#define CL (SPC * 512)

static int bits;
static int secs(void) { return bits == 12 ? 16000 : 32768; }

static void image(int fd) {
  uint8_t s[512] = { 0xeb, 0x3c, 0x90, 'a', 'i', 'o', 's', ' ', ' ', ' ', ' ' };
  int fat = bits == 12 ? 12 : bits == 16 ? 32 : 64, res = bits == 32 ? 32 : 1;
  s[11] = 0; s[12] = 2;        // 512
  s[13] = SPC;
  s[14] = res;                 // reserved
  s[16] = 2;                   // FAT の数
  s[18] = bits == 32 ? 0 : 2;  // 根のエントリ 512
  s[19] = secs() & 255; s[20] = secs() >> 8;
  s[21] = 0xf8;
  s[22] = bits == 32 ? 0 : fat;
  s[24] = 32; s[26] = 64;
  int at = bits == 32 ? 64 : 36;
  s[at] = 0x80; s[at + 2] = 0x29; s[at + 3] = 1;
  if (bits == 32) s[36] = fat, s[44] = 2, s[48] = 1; // FAT の長さ、根のクラスタ、空きの数のセクタ
  sprintf((char *)s + at + 7, "FATFULL    FAT%d   ", bits);
  s[510] = 0x55; s[511] = 0xaa;
  CHECK(pwrite(fd, s, 512, 0) == 512, "pwrite");
  if (bits == 32) {
    uint8_t i[512] = "RRaA";
    memcpy(i + 484, "rrAa", 4), memset(i + 488, 0xff, 8);
    i[510] = 0x55; i[511] = 0xaa;
    CHECK(pwrite(fd, i, 512, 512) == 512, "pwrite");
  }
  uint8_t f[12] = { 0xf8, 0xff, 0xff, bits == 32 ? 0x0f : bits == 16 ? 0xff : 0 }, last[] = { 0xff, 0xff, 0xff, 0x0f, 0xff, 0xff, 0xff, 0x0f };
  if (bits == 32) memcpy(f + 4, last, 8);
  CHECK(pwrite(fd, f, 12, 512 * res) == 12 && pwrite(fd, f, 12, 512 * (res + fat)) == 12, "pwrite");
}

static char at[64], dev[32];

static int up(void) { return mount(dev, at, "vfat", 0, "") || chdir(at); }

static void again(void) {
  CHECK(!chdir("/"), "chdir");
  CHECK(!umount(at), "umount");
  CHECK(!up(), "mount again");
}

static void put(int fd, int seed, size_t n) {
  char *b = malloc(n);
  for (size_t i = 0; i < n; i++) b[i] = seed * 31 + i * 7 + (i >> 9);
  CHECK(write(fd, b, n) == (ssize_t)n, "write");
  free(b);
}

static int same(int fd, int seed, size_t n) {
  char *b = malloc(n + 1);
  ssize_t r = pread(fd, b, n + 1, 0);
  int ok = r == (ssize_t)n;
  for (size_t i = 0; ok && i < n; i++) ok = b[i] == (char)(seed * 31 + i * 7 + (i >> 9));
  free(b);
  return ok;
}

static void make(const char *p, int seed, size_t n) {
  int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
  CHECK(fd >= 0, "create %s", p);
  put(fd, seed, n);
  close(fd);
}

static int is(const char *p, int seed, size_t n) {
  int fd = open(p, O_RDONLY);
  int ok = fd >= 0 && same(fd, seed, n);
  close(fd);
  return ok;
}

static long blocks(void) {
  struct statfs s;
  statfs(".", &s);
  return s.f_bfree;
}

static ino_t ino(const char *p) {
  struct stat st = { 0 };
  stat(p, &st);
  return st.st_ino;
}

static int run(char **v) {
  char img[300], b[8192];
  struct stat st;
  int fd, l = -1;
  if (!stat(v[1], &st) && S_ISBLK(st.st_mode)) {
    snprintf(dev, sizeof dev, "%s", v[1]);
    fd = open(dev, O_RDWR);
    CHECK(fd >= 0, "open");
    // FAT と根のところを消しておく
    static char zero[1 << 20];
    CHECK(pwrite(fd, zero, sizeof zero, 0) == sizeof zero, "pwrite");
    image(fd);
    fsync(fd);
    close(fd);
  } else {
    snprintf(img, sizeof img, "%s/fatfull.img", v[1]);
    fd = open(img, O_RDWR | O_CREAT | O_TRUNC, 0600);
    CHECK(fd >= 0 && !ftruncate(fd, secs() * 512), "open");
    image(fd);
    int ctl = open("/dev/loop-control", O_RDWR), n = ctl < 0 ? -1 : ioctl(ctl, LOOP_CTL_GET_FREE);
    snprintf(dev, sizeof dev, "/dev/loop%d", n);
    l = open(dev, O_RDWR);
    errno = 0;
    CHECK(mount(dev, "/tmp", "vfat", 0, "") && (errno == EIO || errno == ENODEV), "mount an empty loop");
    struct loop_config lc = { .fd = fd, .info = { .lo_flags = LO_FLAGS_AUTOCLEAR } };
    if (l < 0 || ioctl(l, LOOP_CONFIGURE, &lc)) return perror(dev), 2;
    unlink(img);
  }
  if (unshare(CLONE_NEWNS) || mount("none", "/", 0, MS_REC | MS_PRIVATE, 0)) return perror("unshare"), 2;
  strcpy(at, "/tmp/fatfull.XXXXXX");
  CHECK(mkdtemp(at) != 0, "mkdtemp");
  if (up()) {
    int no = errno == ENODEV;
    perror("mount");
    rmdir(at);
    return no ? printf("ok (no vfat)\n"), 0 : 2;
  }
  long start = blocks();

  // 写しと read と write が同じものを見る
  for (int seed = 1; seed <= 3; seed++) CHECK(!mapmix(".", seed, 300), "mapmix");

  // 開いたまま消す
  make("gone", 1, 5 * CL + 100);
  fd = open("gone", O_RDWR);
  long before = blocks();
  CHECK(!unlink("gone"), "unlink");
  CHECK(!fstat(fd, &st) && st.st_nlink == 0 && st.st_size == 5 * CL + 100, "nlink %ld size %ld", (long)st.st_nlink, (long)st.st_size);
  make("other", 2, 8 * CL);
  CHECK(same(fd, 1, 5 * CL + 100), "a removed file reads back");
  CHECK(pwrite(fd, "ZZZZ", 4, 6 * CL) == 4, "write to a removed file");
  CHECK(pread(fd, b, 4, 6 * CL) == 4 && !memcmp(b, "ZZZZ", 4), "read it back");
  CHECK(is("other", 2, 8 * CL), "the file made after it");
  close(fd);
  CHECK(blocks() == before + 6 - 8, "%ld free, %ld before", blocks(), before);
  unlink("other");
  CHECK(blocks() == start, "%ld free, %ld at the start", blocks(), start);

  // 名前のないファイル (O_TMPFILE。Linux 7.5 から) に、あとから 1 度だけ名前をつける
  fd = open(".", O_RDWR | O_TMPFILE, 0644);
  if (fd >= 0) {
    put(fd, 9, 3 * CL + 7);
    CHECK(!fstat(fd, &st) && st.st_nlink == 0 && st.st_size == 3 * CL + 7, "a file without a name: %ld links", (long)st.st_nlink);
    CHECK(blocks() == start - 4, "%ld free, %ld at the start", blocks(), start);
    ino_t i = st.st_ino;
    make("taken", 2, 10);
    errno = 0;
    CHECK(linkat(fd, "", AT_FDCWD, "taken", AT_EMPTY_PATH) < 0 && errno == EEXIST, "a name that is taken");
    CHECK(!mkdir("in", 0755) && !linkat(fd, "", AT_FDCWD, "in/A long name, at last.efi", AT_EMPTY_PATH), "give it a name");
    CHECK(is("in/A long name, at last.efi", 9, 3 * CL + 7) && ino("in/A long name, at last.efi") == i, "it is there");
    CHECK(!fstat(fd, &st) && st.st_nlink == 1, "%ld links", (long)st.st_nlink);
    errno = 0;
    CHECK(linkat(fd, "", AT_FDCWD, "twice", AT_EMPTY_PATH) < 0 && errno == EPERM, "FAT has no hard links");
    CHECK(pwrite(fd, "more", 4, 3 * CL + 7) == 4 && !ftruncate(fd, 3 * CL + 7), "write to it");
    close(fd);
    again();
    CHECK(is("in/A long name, at last.efi", 9, 3 * CL + 7) && is("taken", 2, 10), "after a mount again");
    // 消したファイルと O_EXCL のものには、つけられない。名前のないまま閉じれば、クラスタは返る
    fd = open("taken", O_RDWR);
    errno = 0;
    CHECK(!unlink("taken") && linkat(fd, "", AT_FDCWD, "back", AT_EMPTY_PATH) < 0 && errno == ENOENT, "link a removed file");
    close(fd);
    fd = open("in", O_RDWR | O_TMPFILE | O_EXCL, 0644);
    put(fd, 9, 2 * CL);
    errno = 0;
    CHECK(linkat(fd, "", AT_FDCWD, "back", AT_EMPTY_PATH) < 0 && errno == ENOENT, "link a file made with O_EXCL");
    close(fd);
    CHECK(!unlink("in/A long name, at last.efi") && !rmdir("in") && blocks() == start, "%ld free, %ld at the start", blocks(), start);
  } else CHECK(errno == EOPNOTSUPP, "O_TMPFILE");

  // 名前を変える
  CHECK(!mkdir("dir", 0755) && !mkdir("dir/sub", 0755) && !mkdir("two", 0755), "mkdir");
  make("dir/A long name of a file.txt", 3, 3000);
  make("two/old", 4, 4000);
  fd = open("dir/A long name of a file.txt", O_RDWR);
  ino_t i = ino("dir/A long name of a file.txt"), d = ino("dir/sub");
  CHECK(!rename("dir/A long name of a file.txt", "two/moved"), "rename");
  CHECK(ino("two/moved") == i, "ino after rename");
  CHECK(!fstat(fd, &st) && st.st_ino == i && st.st_size == 3000 && st.st_nlink == 1, "fstat after rename");
  CHECK(pwrite(fd, "tail", 4, 3000) == 4 && !ftruncate(fd, 3000), "write after rename");
  CHECK(!stat("two/moved", &st) && st.st_size == 3000, "size after rename: %ld", (long)st.st_size);
  CHECK(!rename("two/moved", "two/old"), "rename over a file");
  CHECK(is("two/old", 3, 3000) && access("two/moved", F_OK) && same(fd, 3, 3000), "after rename over a file");
  CHECK(!rename("two/old", "two/OLD"), "rename to other case");
  CHECK(is("two/OLD", 3, 3000) && is("two/old", 3, 3000), "after rename to other case");
  close(fd);
  fd = open("dir/sub", O_RDONLY | O_DIRECTORY);
  CHECK(ino("dir/sub") == d, "ino of an open directory");
  CHECK(!rename("dir/sub", "two/sub") && ino("two/sub") == d, "rename a directory");
  CHECK(!fstatat(fd, "..", &st, 0) && st.st_ino == ino("two"), ".. of an open directory after it moved");
  close(fd);
  CHECK(!stat("two/sub/..", &st) && st.st_ino == ino("two"), ".. of a moved directory");
  errno = 0;
  CHECK(rename("two", "two/sub/two") < 0 && errno == EINVAL, "rename into itself");
  CHECK(!mkdir("two/sub/x", 0755), "mkdir");
  errno = 0;
  CHECK(rename("dir", "two/sub") < 0 && errno == ENOTEMPTY, "rename over a directory with something");
  CHECK(!rmdir("two/sub/x") && !rename("dir", "two/sub"), "rename over an empty directory");

  // 入れかえる (2 /* RENAME_EXCHANGE */)
  CHECK(!mkdir("ex", 0755) && !mkdir("ex/d", 0755) && !mkdir("ex/d/in", 0755), "mkdir");
  make("ex/A long name for the exchange", 6, 2500);
  make("ex/d/b", 7, 700);
  make("e", 8, 5000);
  fd = open("ex/A long name for the exchange", O_RDWR);
  i = ino("ex/A long name for the exchange");
  before = blocks();
  CHECK(!syscall(SYS_renameat2, AT_FDCWD, "ex/A long name for the exchange", AT_FDCWD, "ex/d/b", 2 /* RENAME_EXCHANGE */), "exchange 2 files");
  CHECK(is("ex/A long name for the exchange", 7, 700) && is("ex/d/b", 6, 2500) && same(fd, 6, 2500), "after the exchange");
  CHECK(ino("ex/d/b") == i && ino("ex/A long name for the exchange") != i, "ino after the exchange");
  CHECK(pwrite(fd, "tail", 4, 2500) == 4 && !ftruncate(fd, 2500) && is("ex/A long name for the exchange", 7, 700), "write after the exchange");
  CHECK(!syscall(SYS_renameat2, AT_FDCWD, "ex/d", AT_FDCWD, "e", 2 /* RENAME_EXCHANGE */), "exchange a directory and a file");
  CHECK(is("ex/d", 8, 5000) && is("e/b", 6, 2500) && same(fd, 6, 2500), "after it");
  CHECK(!stat("e/..", &st) && st.st_ino == ino("."), ".. of the exchanged directory");
  CHECK(!stat("ex", &st) && st.st_nlink == 2, "links of the directory it left: %ld", (long)st.st_nlink);
  errno = 0;
  CHECK(syscall(SYS_renameat2, AT_FDCWD, "e", AT_FDCWD, "e/in", 2 /* RENAME_EXCHANGE */) < 0 && errno == EINVAL, "exchange a directory and one in it");
  errno = 0;
  CHECK(syscall(SYS_renameat2, AT_FDCWD, "e", AT_FDCWD, "nope", 2 /* RENAME_EXCHANGE */) < 0 && errno == ENOENT, "exchange with nothing");
  errno = 0;
  CHECK(syscall(SYS_renameat2, AT_FDCWD, "ex/d", AT_FDCWD, "e/z", 4 /* RENAME_WHITEOUT */) < 0 && errno == EINVAL, "vfat has no whiteout");
  CHECK(blocks() == before, "%ld free, %ld before the exchanges", blocks(), before);
  close(fd);
  again();
  CHECK(is("ex/A long name for the exchange", 7, 700) && is("ex/d", 8, 5000) && is("e/b", 6, 2500) && !access("e/in/../b", F_OK), "after a mount again");
  CHECK(!unlink("ex/A long name for the exchange") && !unlink("ex/d") && !unlink("e/b") && !rmdir("e/in") && !rmdir("e") && !rmdir("ex"), "remove them");

  // 0 で埋まるか (前の中身が見えない)
  make("junk", 5, 40 * CL);
  unlink("junk");
  fd = open("hole", O_RDWR | O_CREAT, 0644);
  CHECK(pwrite(fd, "a", 1, 10) == 1 && pwrite(fd, "b", 1, 3 * CL + 5) == 1 && !ftruncate(fd, 5 * CL + 9), "a hole");
  CHECK(!ftruncate(fd, 5 * CL + 3) && !ftruncate(fd, 5 * CL + 500), "ftruncate");
  static char big[8 * CL];
  CHECK(pread(fd, big, sizeof big, 0) == 5 * CL + 500, "size of the hole");
  int dirty = 0;
  for (int k = 0; k < 5 * CL + 500; k++) dirty += big[k] != (k == 10 ? 'a' : k == 3 * CL + 5 ? 'b' : 0);
  CHECK(!dirty, "%d bytes of a hole are not 0", dirty);
  // 写しから書いて msync
  char *m = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  if (m != MAP_FAILED) memcpy(m + 100, "written by msync", 16);
  CHECK(m != MAP_FAILED && !msync(m, 4096, MS_SYNC) && !munmap(m, 4096), "msync");
  close(fd);
  again();
  CHECK(is("two/OLD", 3, 3000) && !access("two/sub", F_OK) && access("dir", F_OK), "after a mount again");
  fd = open("hole", O_RDONLY);
  memset(big, 1, sizeof big);
  CHECK(pread(fd, big, sizeof big, 0) == 5 * CL + 500 && !memcmp(big + 100, "written by msync", 16) && !big[2000] && big[10] == 'a' && big[3 * CL + 5] == 'b', "the hole after a mount again");
  close(fd);

  // いっぱい。両方のディレクトリのクラスタを、エントリでぴったりに
  CHECK(!mkdir("full", 0755), "mkdir");
  char name[64];
  for (int k = 0; k < CL / 32 - 2; k++) {
    sprintf(name, "full/F%d", k);
    close(open(name, O_CREAT | O_WRONLY, 0644));
  }
  before = blocks();
  fd = open("big", O_RDWR | O_CREAT, 0644);
  static char chunk[3 * CL + 1000];
  memset(chunk, 'q', sizeof chunk);
  long wrote = 0;
  ssize_t r;
  while ((r = write(fd, chunk, sizeof chunk)) > 0) wrote += r;
  CHECK(r < 0 && errno == ENOSPC, "write until it is full");
  while ((r = write(fd, chunk, CL)) > 0) wrote += r; // Linux はページごとなので、のこりの 1 クラスタも
  CHECK(wrote == before * CL && !blocks(), "%ld of %ld bytes, %ld blocks free", wrote, before * CL, blocks());
  CHECK(!fstat(fd, &st) && st.st_size == wrote, "size %ld of %ld", (long)st.st_size, wrote);
  errno = 0;
  CHECK(mkdir("nodir", 0755) < 0 && errno == ENOSPC, "mkdir on a full disk");
  errno = 0;
  CHECK(rename("two/OLD", "full/A long name that needs a cluster") < 0 && errno == ENOSPC, "rename on a full disk");
  CHECK(is("two/OLD", 3, 3000), "the old name after a failed rename");
  errno = 0;
  CHECK(rename("two/OLD", "full/F0") == 0 && is("full/F0", 3, 3000), "rename over a file on a full disk");
  // 1 つだけあける: mkdir はできるが、いっぱいのディレクトリの中には (エントリのクラスタも要るので) できない
  CHECK(!ftruncate(fd, wrote - CL) && blocks() == 1, "%ld blocks free", blocks());
  errno = 0;
  CHECK(mkdir("full/a long name of a directory", 0755) < 0 && errno == ENOSPC, "mkdir in a full directory");
  CHECK(blocks() == 1, "%ld blocks free after a failed mkdir", blocks());
  CHECK(!mkdir("dir", 0755) && blocks() == 0, "mkdir");
  close(fd);
  again();
  CHECK(is("full/F0", 3, 3000) && access("two/OLD", F_OK), "after a mount again");
  CHECK(!stat("big", &st) && st.st_size == wrote - CL && !blocks(), "size %ld, %ld blocks free", (long)st.st_size, blocks());
  unlink("big");
  unlink("hole");
  for (int k = 0; k < CL / 32 - 2; k++) {
    sprintf(name, "full/F%d", k);
    CHECK(!unlink(name), "unlink %s", name);
  }
  CHECK(!rmdir("full") && !rmdir("dir") && !rmdir("two/sub") && !rmdir("two"), "rmdir");
  CHECK(blocks() == start, "%ld free, %ld at the start", blocks(), start);
  CHECK(!chdir("/") && !umount(at), "umount");
  rmdir(at);
  close(l);
  printf("%s FAT%d\n", bad ? "FAIL" : "ok", bits);
  return bad != 0;
}

int main(int c, char **v) {
  if (c < 2) return printf("usage: fatfull DEV | DIR\n"), 2;
  int st = 0, r;
  for (int i = 0; i < 3 && !st; i++) {
    bits = (int[]){ 16, 12, 32 }[i];
    fflush(stdout);
    pid_t p = fork();
    if (!p) exit(run(v));
    if (waitpid(p, &r, 0) != p) return 2;
    st = WIFEXITED(r) ? WEXITSTATUS(r) : 2;
  }
  printf("%s\n", st ? "FAIL" : "ok");
  return st;
}
