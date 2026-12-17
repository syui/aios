// /proc/self/maps のパスが / から始まるか (カーネル: vm.rs の maps_text)。前は usr/bin/... のように先頭の / が
// なく、VLC (config_GetLibDir) は自分の行の最初の / から先を自分のディレクトリと見るので、/opt/c/lib ではなく
// /c/lib/vlc にプラグインを探して 1 つも読めなかった。自分 (/proc/self/exe) の行があることも見る。aios の中で動かす
// (aarch64-linux-gnu-gcc -O2 -static -o procmaps test/procmaps.c)
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

static char whole[1 << 20], part[1 << 20];

// たくさん写しているプロセスの maps を 64 バイトずつ読む: 中身はまとめて読んだものと同じで、1 秒もかからない。開いた口ごとに
// 1 度作って、つづきはそれを切って渡す (Linux の seq_file。aios は read のたびにみな作りなおしていて、そのあいだ大きな
// ロックを持ったままなので、ゲームの maps を読むと 1 回ごとに 30 ms、どの CPU のカーネルも止まった)。read と pread で
static int small_reads(void) {
  enum { N = 4000 };
  char *m = mmap(0, N * 4096ul, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  for (int i = 0; m != MAP_FAILED && i < N; i += 2) {
    mprotect(m + i * 4096ul, 4096, PROT_READ | PROT_WRITE);
  }
  int bad = 0;
  for (int pos = 0; pos < 2; pos++) {
    int fd = open("/proc/self/maps", O_RDONLY);
    ssize_t n, len = 0, got = 0;
    while ((n = read(fd, whole + len, sizeof whole - len)) > 0) {
      len += n;
    }
    lseek(fd, 0, SEEK_SET);
    struct timespec a, b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    while ((n = pos ? pread(fd, part + got, 64, got) : read(fd, part + got, 64)) > 0) {
      got += n;
    }
    clock_gettime(CLOCK_MONOTONIC, &b);
    long ms = (b.tv_sec - a.tv_sec) * 1000 + (b.tv_nsec - a.tv_nsec) / 1000000;
    if (len < N * 40 || got != len || memcmp(whole, part, len) || ms > 1000) {
      printf("FAIL %s by 64 bytes: %zd of %zd bytes, %s, %ld ms\n", pos ? "pread" : "read", got, len, memcmp(whole, part, len) ? "differs" : "same", ms);
      bad = 1;
    }
    close(fd);
  }
  munmap(m, N * 4096ul);
  return bad;
}

int main(void) {
  char exe[PATH_MAX];
  ssize_t n = readlink("/proc/self/exe", exe, sizeof exe - 1);
  if (n <= 0) {
    perror("readlink /proc/self/exe");
    return 1;
  }
  exe[n] = 0;
  FILE *f = fopen("/proc/self/maps", "r");
  if (!f) {
    perror("/proc/self/maps");
    return 1;
  }
  char line[1024];
  int fail = 0, self = 0, paths = 0;
  while (fgets(line, sizeof line, f)) {
    line[strcspn(line, "\n")] = 0;
    // 開始-終わり 権限 オフセット デバイス inode パス (パスの前の空白は 1 つとはかぎらない)
    char *p = line;
    for (int i = 0; i < 5 && p; i++) {
      p = strchr(p, ' ');
      if (p) {
        while (*p == ' ') {
          p++;
        }
      }
    }
    if (!p || !*p) {
      continue;
    }
    paths++;
    if (*p != '/' && *p != '[') {
      printf("FAIL not absolute: %s\n", line);
      fail = 1;
    }
    if (!strcmp(p, exe)) {
      self = 1;
    }
  }
  fclose(f);
  if (!paths) {
    puts("FAIL no paths in /proc/self/maps");
    fail = 1;
  }
  if (!self) {
    printf("FAIL no line for %s\n", exe);
    fail = 1;
  }
  fail |= small_reads();
  puts(fail ? "procmaps: FAIL" : "procmaps: ok");
  return fail;
}
