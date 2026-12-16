// ふつうのファイルの read は、終わりでないところで短く返らないか。ext4 のファイルをディスクから読んでいるあいだに、ほかの
// スレッドが同じファイルシステムに書く (前の aios は、読んでいる途中に書かれると、そこまでの長さで返した: 大きさどおりに
// 読めなければしくじりとするプログラムがある)。Linux でも同じ出力。
//   aarch64-linux-gnu-gcc -O2 -static -pthread -o test/bin/readshort test/readshort.c
//   readshort [-m MiB] [DIR]   DIR に MiB (既定 32) のファイルを作り、キャッシュを捨てて (/proc/sys/vm/drop_caches に書けなければ
//   posix_fadvise だけ)、256 KiB ずつ read と pread で読む。"short: N"、"wrong: N" (中身のちがうページ)。N が 0 なら 0 で終わる
#define _GNU_SOURCE
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static char dir[400] = ".";
static volatile int stop;

static void *writer(void *a) {
  char p[512], b[4096];
  long n = 0;
  memset(b, 7, sizeof b);
  snprintf(p, sizeof p, "%s/readshort.w%ld", dir, (long)a);
  while (!stop) {
    int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0600);
    if (fd < 0) break;
    for (int i = 0; i < 16 && !stop; i++, n++) {
      if (write(fd, b, sizeof b) < 0) break;
      usleep(200);
    }
    close(fd);
  }
  unlink(p);
  return (void *)n;
}

static void drop(int fd) {
  sync();
  posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
  int d = open("/proc/sys/vm/drop_caches", O_WRONLY);
  if (d >= 0) {
    if (write(d, "3", 1) < 0) perror("drop_caches");
    close(d);
  }
}

int main(int c, char **v) {
  size_t mib = 32, n = 256 << 10;
  for (int o; (o = getopt(c, v, "m:")) != -1;)
    if (o == 'm') mib = atol(optarg);
    else return 2;
  if (optind < c) snprintf(dir, sizeof dir, "%s", v[optind]);
  char p[512];
  snprintf(p, sizeof p, "%s/readshort.data", dir);
  int fd = open(p, O_RDWR | O_CREAT | O_TRUNC, 0600);
  unsigned *b = malloc(n);
  if (fd < 0 || !b) return perror(p), 2;
  size_t size = mib << 20, words = n / 4;
  for (size_t at = 0; at < size; at += n) {
    for (size_t i = 0; i < words; i++) b[i] = (at / 4 + i) * 2654435761u;
    if (write(fd, b, n) != (ssize_t)n) return perror("write"), 2;
  }
  fsync(fd);
  pthread_t t[2];
  long shorts = 0, wrong = 0;
  for (int how = 0; how < 2; how++) {
    drop(fd);
    stop = 0;
    for (long i = 0; i < 2; i++) pthread_create(&t[i], 0, writer, (void *)i);
    lseek(fd, 0, SEEK_SET);
    for (size_t at = 0; at < size;) {
      size_t want = n < size - at ? n : size - at;
      memset(b, 0, n);
      ssize_t k = how ? pread(fd, b, want, at) : read(fd, b, want);
      if (k <= 0) return perror("read"), 2;
      if ((size_t)k != want) shorts++;
      for (ssize_t i = 0; i < k / 4; i += 1024) wrong += b[i] != (unsigned)(at / 4 + i) * 2654435761u;
      at += k;
    }
    stop = 1;
    for (int i = 0; i < 2; i++) pthread_join(t[i], 0);
  }
  unlink(p);
  printf("short: %ld\nwrong: %ld\n", shorts, wrong);
  return shorts || wrong;
}
