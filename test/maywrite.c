// 書けるようにできない写し (Linux の VM_MAYWRITE のないもの): 読むだけで開いたファイル、書くのを封じた memfd、SHM_RDONLY の
// 共有メモリ。mprotect でも /proc/self/mem からも書けず、ファイルは変わらない。答えは Linux 7.3 で見たもの
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/shm.h>
#include <sys/wait.h>
#include <unistd.h>
#define RW (PROT_READ | PROT_WRITE)

static int bad;

static void is(const char *what, long r, int want) {
  int got = r == -1 ? errno : 0;
  if (got != want) {
    printf("FAIL %s: %s, want %s\n", what, strerror(got), strerror(want));
    bad++;
  }
}

static void *map(const char *what, int prot, int flags, int fd, int want) {
  void *p = mmap(0, 8192, prot, flags, fd, 0);
  is(what, (long)p, want);
  return p;
}

static void file(const char *what, int fd, const char *want) {
  char b[9] = {0};
  pread(fd, b, 8, 0);
  if (strcmp(b, want)) {
    printf("FAIL %s: the file says %s, want %s\n", what, b, want);
    bad++;
  }
}

// ptrace と同じ書き方 (Linux の FOLL_FORCE)
static long force(void *at) {
  int f = open("/proc/self/mem", O_RDWR);
  long r = pwrite(f, "FORCED!!", 8, (off_t)at);
  int e = errno;
  close(f);
  errno = e;
  return r;
}

int main(void) {
  setvbuf(stdout, 0, _IONBF, 0);
  const char *name = "maywrite.txt";
  unlink(name);
  int w = open(name, O_CREAT | O_RDWR, 0444);
  ftruncate(w, 8192);
  pwrite(w, "original", 8, 0);

  int r = open(name, O_RDONLY);
  char *p = map("shared, read only", PROT_READ, MAP_SHARED, r, 0);
  map("shared, write", RW, MAP_SHARED, r, EACCES);
  is("mprotect", mprotect(p, 8192, RW), EACCES);
  is("mprotect write only", mprotect(p, 4096, PROT_WRITE), EACCES);
  is("mprotect read", mprotect(p, 8192, PROT_READ), 0);
  is("/proc/self/mem", force(p), EIO);
  // fd を閉じても、子でも
  int r2 = dup(r);
  close(r);
  is("mprotect after close", mprotect(p, 8192, RW), EACCES);
  if (fork() == 0) _exit(mprotect(p, 4096, RW) == -1 && errno == EACCES ? 0 : 1);
  int st;
  wait(&st);
  errno = 0;
  is("mprotect in a child", st ? -1 : 0, 0);
  // 半分だけ写しなおしても、残りはそのまま
  mmap(p, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
  is("mprotect the rest", mprotect(p + 4096, 4096, RW), EACCES);
  // ページの並べかえ (remap_file_pages) と、縮めたもの (mremap) も、そのまま
  p = map("remap", PROT_READ, MAP_SHARED, r2, 0);
  is("remap_file_pages", remap_file_pages(p, 4096, 0, 1, 0), EINVAL);
  is("mprotect after remap_file_pages", mprotect(p, 4096, RW), EACCES);
  is("mremap", (long)mremap(p, 8192, 4096, 0), 0);
  is("mprotect after mremap", mprotect(p, 4096, RW), EACCES);
  file("read only", r2, "original");

  // 自分だけの写しは書けて、ファイルは変わらない
  p = map("private", PROT_READ, MAP_PRIVATE, r2, 0);
  is("mprotect private", mprotect(p, 8192, RW), 0);
  strcpy(p, "mine");
  file("private", r2, "original");

  // 書けるように開いたものは書ける
  p = map("shared, opened to write", PROT_READ, MAP_SHARED, w, 0);
  is("mprotect shared", mprotect(p, 8192, RW), 0);
  strcpy(p, "through");
  file("shared", r2, "through");

  // 前の領域は変わって、書けない領域のところで EACCES
  char *a = map("two areas", PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  mmap(a + 4096, 4096, PROT_READ, MAP_SHARED | MAP_FIXED, r2, 0);
  is("mprotect two areas", mprotect(a, 8192, RW), EACCES);
  if (fork() == 0) *a = 1, _exit(0);
  wait(&st);
  errno = 0;
  is("the first area", st ? -1 : 0, 0);

  // 封じた memfd。FUTURE_WRITE は、前からの写しはそのまま
  for (int future = 0; future < 2; future++) {
    int m = memfd_create("maywrite", MFD_ALLOW_SEALING);
    ftruncate(m, 8192);
    char *old = future ? map("memfd", PROT_READ, MAP_SHARED, m, 0) : 0;
    is("seal", fcntl(m, F_ADD_SEALS, future ? F_SEAL_FUTURE_WRITE : F_SEAL_WRITE), 0);
    map("sealed, write", RW, MAP_SHARED, m, EPERM);
    p = map("sealed, read", PROT_READ, MAP_SHARED, m, 0);
    is("mprotect sealed", mprotect(p, 8192, RW), EACCES);
    is("remap_file_pages sealed", remap_file_pages(p, 4096, 0, 1, 0), 0);
    is("mprotect sealed, after remap_file_pages", mprotect(p, 4096, RW), EACCES);
    map("sealed, private", RW, MAP_PRIVATE, m, 0);
    if (old) is("mprotect from before the seal", mprotect(old, 8192, RW), 0);
    close(m);
  }

  int id = shmget(IPC_PRIVATE, 4096, IPC_CREAT | 0600);
  p = shmat(id, 0, SHM_RDONLY);
  shmctl(id, IPC_RMID, 0);
  is("mprotect SHM_RDONLY", mprotect(p, 4096, RW), EACCES);

  unlink(name);
  printf(bad ? "maywrite: %d FAILED\n" : "maywrite: ok\n", bad);
  return bad != 0;
}
