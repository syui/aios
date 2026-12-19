// 小さいファイルをたくさん作って書き出すときの、ディスクへの書きこみの回数 (カーネル: extfs.rs の small と resv_close。
// Linux の mballoc の locality group と ext4_release_file)
//   使いこんだディスク (1 ブロックの穴がたくさん) でも、小さいファイルはつづいたところに詰める: 前は穴に 1 つずつ入って、
//   4 KiB の書きこみがファイルの数だけ出た (おそい USB メモリで 30 KB/s)。何回かに分けて書くファイルも、閉じればすぐあとに。
//   ./smallfiles [DIR] (root のディスクの ext4 の上で。ほかに書いているものがいないときに)
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <unistd.h>

enum { HOLES = 4000, FILES = 1000 };
static int bad;

static long writes(void) {
  struct stat st;
  char p[100], line[300];
  long v[5] = {0};
  stat(".", &st);
  snprintf(p, sizeof p, "/sys/dev/block/%u:%u/stat", major(st.st_dev), minor(st.st_dev));
  FILE *f = fopen(p, "r");
  if (!f || !fgets(line, sizeof line, f))
    return -1;
  fclose(f);
  sscanf(line, "%ld %ld %ld %ld %ld", v, v + 1, v + 2, v + 3, v + 4);
  return v[4];
}

static void put(const char *dir, int i, int parts, int len) {
  char p[100], b[65536];
  memset(b, 'a' + i % 26, sizeof b);
  snprintf(p, sizeof p, "%s/%d", dir, i);
  int fd = open(p, O_CREAT | O_WRONLY | O_TRUNC, 0644);
  for (int k = 0; k < parts; k++)
    if (write(fd, b, len) != len)
      printf("FAIL write %s: %s\n", p, strerror(errno)), bad++;
  close(fd);
}

// すべて正しく読めるか
static void check(const char *dir, int n, int size) {
  static char b[1 << 20];
  for (int i = 0; i < n; i++) {
    char p[100];
    snprintf(p, sizeof p, "%s/%d", dir, i);
    int fd = open(p, O_RDONLY), got = read(fd, b, sizeof b), ok = got == size;
    for (int k = 0; ok && k < got; k++)
      ok = b[k] == 'a' + i % 26;
    close(fd);
    if (!ok) {
      printf("FAIL %s: %d bytes or wrong contents\n", p, got);
      bad++;
      return;
    }
  }
}

static void clean(const char *dir) {
  DIR *d = opendir(dir);
  for (struct dirent *e; d && (e = readdir(d));)
    if (e->d_name[0] != '.')
      unlinkat(dirfd(d), e->d_name, 0);
  if (d)
    closedir(d);
  rmdir(dir);
}

static void run(const char *name, int procs, int parts, int len, long most) {
  sync();
  long w = writes();
  for (int p = 0; p < procs; p++)
    if (!fork()) {
      bad = 0;
      char d[20];
      snprintf(d, sizeof d, "n%d", p);
      mkdir(d, 0755);
      for (int i = 0; i < FILES; i++)
        put(d, i, parts, len);
      _exit(bad != 0);
    }
  for (int st; wait(&st) > 0;)
    bad += st != 0;
  sync();
  w = writes() - w;
  printf("%s %s: %ld writes for %d files (at most %ld)\n", w <= most ? "ok" : "FAIL", name, w, procs * FILES, most);
  bad += w > most;
  for (int p = 0; p < procs; p++) {
    char d[20];
    snprintf(d, sizeof d, "n%d", p);
    check(d, FILES, parts * len);
    clean(d);
  }
}

int main(int argc, char **argv) {
  char t[] = "smallfiles.XXXXXX";
  if (argc > 1 && chdir(argv[1]))
    return perror(argv[1]), 1;
  if (!mkdtemp(t) || chdir(t))
    return perror(t), 1;
  if (writes() < 0)
    return printf("no disk statistics here\n"), 0;
  // 1 ブロックの穴を、まばらに
  mkdir("h", 0755);
  for (int i = 0; i < HOLES; i++)
    put("h", i, 1, 4096);
  sync();
  for (int i = 0; i < HOLES; i += 2) {
    char p[30];
    snprintf(p, sizeof p, "h/%d", i);
    unlink(p);
  }
  sync();
  run("4 KiB in one write", 1, 1, 4096, FILES / 8);
  run("12 KiB in three writes", 1, 3, 4096, FILES / 8);
  run("4 processes, 8 KiB in two writes", 4, 2, 4096, 4 * FILES / 8);
  clean("h");
  chdir("..");
  rmdir(t);
  printf("smallfiles: %d failed\n", bad);
  return bad != 0;
}
