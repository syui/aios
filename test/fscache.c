// ファイルシステムだけが持つキャッシュ (ページの表にはもうないもの) も、/proc/meminfo の Cached と MemAvailable に入るか。
// 前は表にあるページだけを数えたので、表の上限をこえたぶんや、表から外したぶんは、だれのものでもない RAM に見えて、
// MemAvailable が何 GB も少なく出た (捨てれば使えるのに)
//   root で (aios の /proc/ai/mem を読む)。./fscache [DIR [MB]]   DIR は ext4 の書けるところ。MB は書くファイルの大きさ (既定は、aios なら表の上限 (/proc/ai/mem の
//   page_cache の max) より 160 MiB 大きく、なければ 256。1 GiB をこえるなら何もしない)
// どれも Linux でも ok。1 行に ok か FAIL、おしまいに fscache: N failed
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

enum { MB = 1 << 20 };
static int bad;
static void ok(int good, const char *name, const char *text, long a, long b) {
  printf("%s %s: ", good ? "ok  " : "FAIL", name), printf(text, a, b), puts(""), fflush(stdout);
  bad += !good;
}
static char now[1 << 13];
static void look(void) {
  int f = open("/proc/meminfo", O_RDONLY), n = read(f, now, sizeof now - 1);
  close(f), now[n > 0 ? n : 0] = 0;
}
// 行の値 (MiB)
static long mb(const char *key) {
  char *p = strstr(now, key);
  return p ? strtol(p + strlen(key), 0, 10) / 1024 : -1;
}
static long gone(long was, long is) { return was > is ? was - is : is - was; }

int main(int c, char **v) {
  static char mem[1 << 16];
  int g = open("/proc/ai/mem", O_RDONLY), n = g < 0 ? 0 : read(g, mem, sizeof mem - 1);
  char *max = n > 0 ? strstr(mem, "\"max\":") : 0;
  // 上限が分からないと、入りきる大きさで試して、何も確かめずに ok と言ってしまう
  if (!max && !access("/proc/ai", F_OK)) return puts("FAIL root: cannot read /proc/ai/mem (run it as root)\nfscache: 1 failed"), 1;
  long size = c > 2 ? atol(v[2]) : max ? atol(max + 6) / 256 + 160 : 256;
  // キャッシュの帳面 (1 枚に 200 バイトほど) は、ほんとうに RAM を使うので、大きさに合わせて
  const long SLACK = 48 + size / 16;
  if (size > 1024 && c < 3) return printf("ok   (skipped: it takes a file of %ld MiB)\nfscache: 0 failed\n", size), 0;
  char path[256], *buf = malloc(MB);
  snprintf(path, sizeof path, "%s/fscache.tmp", c > 1 ? v[1] : ".");
  int f = open(path, O_CREAT | O_TRUNC | O_RDWR, 0600);
  unlink(path), memset(buf, 7, MB);
  look();
  long total = mb("MemTotal:"), avail = mb("MemAvailable:");
  if (avail < size + 256) return printf("ok   (skipped: %ld MiB available)\nfscache: 0 failed\n", avail), 0;
  for (long i = 0; i < size; i++)
    if (write(f, buf, MB) != MB) return perror("write"), 1;
  fsync(f), lseek(f, 0, SEEK_SET);
  while (read(f, buf, MB) > 0);
  look();
  long cached = mb("\nCached:"), all = mb("MemFree:") + cached;
  ok(gone(avail, mb("MemAvailable:")) < SLACK, "read", "MemAvailable went from %ld to %ld MiB by reading a file", avail, mb("MemAvailable:"));
  // 表から外す。捨てたなら MemFree が、まだ持っているなら Cached が、そのぶんを言う
  posix_fadvise(f, 0, 0, POSIX_FADV_DONTNEED), look();
  ok(gone(avail, mb("MemAvailable:")) < SLACK, "dontneed", "MemAvailable %ld -> %ld MiB", avail, mb("MemAvailable:"));
  ok(gone(all, mb("MemFree:") + mb("\nCached:")) < SLACK, "cached", "MemFree + Cached %ld -> %ld MiB", all, mb("MemFree:") + mb("\nCached:"));
  // 2 度読んでも、2 度は数えない
  for (int k = 0; k < 2; k++) {
    lseek(f, 0, SEEK_SET);
    while (read(f, buf, MB) > 0);
  }
  look();
  ok(gone(avail, mb("MemAvailable:")) < SLACK && mb("MemAvailable:") <= total, "again", "MemAvailable %ld -> %ld MiB", avail, mb("MemAvailable:"));
  // 言ったぶんは、ほんとうに使える (キャッシュを捨てて。だれも止めずに)
  long want = mb("MemAvailable:") / 8 * 7;
  int st = 0;
  if (total < 8192) {
    pid_t p = fork();
    if (!p) {
      char *a = mmap(0, want * MB, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
      if (a == MAP_FAILED) _exit(2);
      for (long i = 0; i < want * MB; i += 4096) a[i] = 1;
      _exit(0);
    }
    waitpid(p, &st, 0);
    ok(!st, "use", "took %ld MiB of it (status %ld)", want, st);
    lseek(f, 0, SEEK_SET);
    while (read(f, buf, MB) > 0);
  }
  // 実行ファイルのように写しても
  char *m = mmap(0, size * MB, PROT_READ, MAP_PRIVATE, f, 0);
  volatile long sum = 0;
  for (long i = 0; i < size * MB; i += 4096) sum += m[i];
  look();
  ok(gone(avail, mb("MemAvailable:")) < SLACK, "map", "MemAvailable %ld -> %ld MiB", avail, mb("MemAvailable:"));
  munmap(m, size * MB);
  // ファイルを消せば、キャッシュも消える
  cached = mb("\nCached:"), close(f), look();
  ok(cached - mb("\nCached:") > size - SLACK, "delete", "Cached %ld -> %ld MiB", cached, mb("\nCached:"));
  ok(gone(avail, mb("MemAvailable:")) < SLACK, "after", "MemAvailable %ld -> %ld MiB", avail, mb("MemAvailable:"));
  printf("fscache: %d failed\n", bad);
  return bad != 0;
}
