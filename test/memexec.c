// /proc/PID/mem、maps、smaps、smaps_rollup、environ、auxv、pagemap は、開いたときのメモリのもの (Linux は開くときに mm をつかむ)。
// 開いてから相手が exec したら、新しいプログラムのメモリは読めず、書けない。開きなおせば読める。相手が終わったあとも同じ
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;
#define CHECK(x, ...) do { if (!(x)) { bad++; printf("FAIL %d: ", __LINE__); printf(__VA_ARGS__); printf(" (errno %d)\n", errno); fflush(stdout); } } while (0)

static const char *const names[] = { "mem", "maps", "smaps", "environ", "auxv", "pagemap", "smaps_rollup" };
#define N 7
// 固定の番地に置く、新しいプログラムの秘密
#define AT ((char *)0x200000000000ul)

static ssize_t get(int fd, int k, char *b, size_t n) {
  return pread(fd, b, n, k == 0 ? (off_t)AT : k == 5 ? (off_t)((unsigned long)AT / 4096 * 8) : 0);
}

int main(int c, char **v) {
  if (c > 2) {
    char *p = mmap(AT, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    strcpy(p, "secret");
    char ch = p == AT;
    if (write(atoi(v[1]), &ch, 1) != 1 || read(atoi(v[2]), &ch, 1) != 1) return 1;
    return strcmp(p, "secret") ? 3 : 0;
  }
  int up[2], down[2];
  CHECK(!pipe(up) && !pipe(down), "pipe");
  pid_t kid = fork();
  if (!kid) {
    char ch, a[12], b[12];
    char *p = mmap(AT, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    strcpy(p, "before");
    if (write(up[1], "1", 1) != 1 || read(down[0], &ch, 1) != 1) _exit(1);
    sprintf(a, "%d", up[1]);
    sprintf(b, "%d", down[0]);
    execl("/proc/self/exe", v[0], a, b, NULL);
    _exit(2);
  }
  char ch, path[64], b[4096];
  int fd[N];
  CHECK(read(up[0], &ch, 1) == 1, "read");
  for (int k = 0; k < N; k++) {
    sprintf(path, "/proc/%d/%s", kid, names[k]);
    fd[k] = open(path, k ? O_RDONLY : O_RDWR);
    CHECK(fd[k] >= 0, "open %s", path);
    CHECK(get(fd[k], k, b, k ? sizeof b : 7) > 0, "%s before exec", names[k]);
  }
  CHECK(write(down[1], "1", 1) == 1 && read(up[0], &ch, 1) == 1 && ch, "exec");
  for (int k = 0; k < N; k++) {
    memset(b, 0, sizeof b);
    errno = 0;
    ssize_t n = get(fd[k], k, b, k ? sizeof b : 7);
    // auxv は、つかんだ mm に覚えたものなので、いつまでも見える
    CHECK(k == 6 ? n < 0 && errno == ESRCH : k == 4 ? n > 0 : n == 0, "%s of the old program: %zd %.20s", names[k], n, b);
  }
  CHECK(pwrite(fd[0], "public", 7, (off_t)AT) == 0, "write to mem of the old program");
  for (int k = 0; k < N; k++) {
    sprintf(path, "/proc/%d/%s", kid, names[k]);
    close(fd[k]);
    fd[k] = open(path, k ? O_RDONLY : O_RDWR);
    CHECK(get(fd[k], k, b, k ? sizeof b : 7) > 0, "%s of the new program", names[k]);
  }
  CHECK(get(fd[0], 0, b, 7) == 7 && !strcmp(b, "secret"), "mem of the new program");
  int st;
  CHECK(write(down[1], "1", 1) == 1 && waitpid(kid, &st, 0) == kid && !st, "status %x", st);
  // 片づいたあと (seq_file の maps、smaps、smaps_rollup だけがプロセスを引きなおす)
  for (int k = 0; k < N; k++) {
    errno = 0;
    ssize_t n = get(fd[k], k, b, k ? sizeof b : 7);
    int seq = k == 1 || k == 2 || k == 6;
    CHECK(seq ? n < 0 && errno == ESRCH : k == 4 ? n > 0 : n == 0, "%s after it is gone: %zd", names[k], n);
  }
  printf("%s\n", bad ? "FAIL" : "ok");
  return bad != 0;
}
