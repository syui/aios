// 写し (MAP_SHARED) で書いたページは、書き出したあと、また書くまでディスクへ書かないか。また書いたものは次の fsync で
// ディスクに行き、更新時刻も進むか (Linux の page_mkclean と page_mkwrite)。root で (drop_caches でキャッシュを捨てて、
// ディスクから読みなおして中身をくらべる)
//   test/ldiff.sh --root mapclean @home     (test/vm-ctests.sh では sudo -n ./mapclean $HOME)
// 答えが Linux のものとちがえば数えて、終わりの番号に (「mapclean: N failed」)
// 前の aios は、一度書いたページを写しているあいだずっと、ときどきの書き出しと fsync のたびに書きなおしていた
// (ゲームの中の Chromium が写す 4 MB で、USB のスティックがいつも埋まった)
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define PG 4096
#define N 256 // 1 MiB

// ディスク (名前が数字で終わらないもの: 区画は数えない) の (読んだ, 書いた) セクタの数の合計
static void disk(unsigned long *rd, unsigned long *wr) {
  FILE *f = fopen("/proc/diskstats", "r");
  char l[512], name[64];
  unsigned long r, w, x;
  unsigned ma, mi;
  *rd = *wr = 0;
  while (f && fgets(l, sizeof l, f)) {
    if (sscanf(l, "%u %u %63s %lu %lu %lu %lu %lu %lu %lu", &ma, &mi, name, &x, &x, &r, &x, &x, &x, &w) != 10) continue;
    size_t n = strlen(name);
    if (!n || (name[n - 1] >= '0' && name[n - 1] <= '9') || !strncmp(name, "loop", 4) || !strncmp(name, "ram", 3) || !strncmp(name, "zram", 4) || !strncmp(name, "sr", 2)) continue;
    *rd += r;
    *wr += w;
  }
  if (f) fclose(f);
}

static unsigned char fill(int pg, int ver) {
  return (unsigned char)((pg * 7 + ver * 31) | 1);
}

static void put(char *m, int pg, int ver) {
  memset(m + (size_t)pg * PG, fill(pg, ver), PG);
}

static int failed;

// 答え (Linux と同じなら want) を出して、ちがえば数える
static void say(const char *what, int got, int want) {
  printf("%s: %s\n", what, got ? "yes" : "no");
  failed += got != want;
}

int main(int argc, char **argv) {
  if (argc < 2 || chdir(argv[1])) return 2;
  int want[N];
  unlink("mapclean.bin");
  int fd = open("mapclean.bin", O_RDWR | O_CREAT | O_EXCL, 0644);
  if (fd < 0 || ftruncate(fd, (off_t)N * PG)) return perror("open"), 1;
  char *m = mmap(0, (size_t)N * PG, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  if (m == MAP_FAILED) return perror("mmap"), 1;
  for (int i = 0; i < N; i++) put(m, i, want[i] = 1);
  say("first fsync works", fsync(fd) == 0, 1);

  // 1. 書いたあと何もしない: ときどきの書き出し (aios は 5 秒ごと) を 2 回ほどまたいでも、書かない
  unsigned long r0, w0, r1, w1;
  disk(&r0, &w0);
  sleep(12);
  disk(&r1, &w1);
  say("idle mapping written again", w1 - w0 >= 1024, 0); // 512 KiB (写しの半分)

  // 2. 書き出したあとにまた書く: 更新時刻が進み、次の fsync で書く。その次の fsync は何も書かない
  struct stat s0, s1;
  fstat(fd, &s0);
  usleep(1100000);
  put(m, 3, want[3] = 2);
  put(m, 200, want[200] = 2);
  fstat(fd, &s1);
  say("mtime moves on a write after a sync", s1.st_mtim.tv_sec > s0.st_mtim.tv_sec || (s1.st_mtim.tv_sec == s0.st_mtim.tv_sec && s1.st_mtim.tv_nsec > s0.st_mtim.tv_nsec), 1);
  disk(&r0, &w0);
  int e = fsync(fd);
  disk(&r1, &w1);
  say("fsync writes the pages written since", !e && w1 - w0 >= 16, 1);
  // ディスク全体の数なので、ほかのものの書き出しと重なることがある: 3 度まで
  int quiet = 0;
  for (int k = 0; k < 3 && !quiet; k++) {
    disk(&r0, &w0);
    e = fsync(fd);
    disk(&r1, &w1);
    quiet = !e && w1 - w0 < 16;
  }
  say("fsync with nothing new writes no data", quiet, 1);

  // 3. 書いて、書き出しを待って (aios は 5 秒ごと)、同じページにまた書く: あとのほうが残る
  put(m, 7, 3);
  sleep(7);
  put(m, 7, want[7] = 4);

  // 4. ほかの写しから: fork した子と、同じファイルのもう 1 つの写し
  pid_t c = fork();
  if (c == 0) {
    put(m, 9, 5);
    _exit(0);
  }
  waitpid(c, 0, 0);
  want[9] = 5;
  char *m2 = mmap(0, (size_t)N * PG, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  if (m2 == MAP_FAILED) return perror("mmap 2"), 1;
  put(m2, 11, want[11] = 6);
  say("fsync after more writes works", fsync(fd) == 0, 1);
  munmap(m2, (size_t)N * PG);
  munmap(m, (size_t)N * PG);
  close(fd);

  // 5. キャッシュを捨てて、ディスクから読みなおす
  int dc = open("/proc/sys/vm/drop_caches", O_WRONLY);
  if (dc < 0 || write(dc, "3", 1) != 1) printf("drop_caches failed (not root?)\n"), failed++;
  if (dc >= 0) close(dc);
  disk(&r0, &w0);
  fd = open("mapclean.bin", O_RDONLY);
  static char b[N * PG];
  ssize_t got = read(fd, b, sizeof b);
  disk(&r1, &w1);
  close(fd);
  say("read back from the disk", r1 - r0 >= N * PG / 512, 1);
  int bad = 0;
  for (int i = 0; i < N && got == (ssize_t)sizeof b; i++)
    for (int k = 0; k < PG; k++)
      if ((unsigned char)b[i * PG + k] != fill(i, want[i])) {
        if (bad++ < 5) printf("page %d: byte %d is %u, want %u\n", i, k, (unsigned char)b[i * PG + k], fill(i, want[i]));
        break;
      }
  printf("content after drop_caches: %s\n", got != (ssize_t)sizeof b ? "short read" : bad ? "wrong" : "right");
  failed += got != (ssize_t)sizeof b || bad;
  unlink("mapclean.bin");
  printf("mapclean: %d failed\n", failed);
  return failed > 0;
}
