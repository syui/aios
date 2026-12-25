// process_vm_readv / process_vm_writev (Linux の mm/process_vm_access.c と同じ答え): ほかのプロセスのメモリを、止めずに写す
// (gdb、strace、クラッシュの道具)。読める・書けるページだけ、とちゅうで止まれば、そこまでのバイト数
// gcc -O2 -static -o procvm test/procvm.c
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

#define RW (PROT_READ | PROT_WRITE)
#define ANON (MAP_PRIVATE | MAP_ANONYMOUS)
static long P;
static int n, bad;

static void is(const char *what, long got, long want) {
  n++;
  if (got == want) return;
  bad++;
  printf("FAIL %s: %ld (want %ld)\n", what, got, want);
}
static long rd(long pid, const struct iovec *l, unsigned long ln, const struct iovec *r, unsigned long rn, unsigned long f) {
  long v = syscall(SYS_process_vm_readv, pid, l, ln, r, rn, f);
  return v < 0 ? -errno : v;
}
static long wr(long pid, const struct iovec *l, unsigned long ln, const struct iovec *r, unsigned long rn, unsigned long f) {
  long v = syscall(SYS_process_vm_writev, pid, l, ln, r, rn, f);
  return v < 0 ? -errno : v;
}

int main(void) {
  P = sysconf(_SC_PAGESIZE);
  setvbuf(stdout, 0, _IOLBF, 0);
  // 相手のもの: a[0..4P] は書ける、[4P] は読むだけ、[5P] はなし、[6P] は PROT_NONE
  char *a = mmap(0, 8 * P, RW, ANON, -1, 0);
  for (long i = 0; i < 5 * P; i++) a[i] = i % 251;
  char *sh = mmap(0, P, RW, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  mprotect(a + 4 * P, P, PROT_READ);
  munmap(a + 5 * P, P);
  mprotect(a + 6 * P, P, PROT_NONE);
  int up[2], down[2];
  char c;
  if (pipe(up) || pipe(down)) return 1;
  prctl(PR_SET_PTRACER, -1);
  pid_t kid = fork();
  if (!kid) {
    a[P] = 77; // 子だけのもの
    if (write(up[1], "r", 1) != 1 || read(down[0], &c, 1) != 1) _exit(9);
    // 親が書いたもの
    _exit(a[10] != 'A' || a[P - 1] != 'A' || a[2 * P] != 'B' || a[2 * P + 99] != 'B' || a[2 * P + 100] != (2 * P + 100) % 251 || a[P] != 77);
  }
  if (read(up[0], &c, 1) != 1) return 1;

  char *b = mmap(0, 4 * P, RW, ANON, -1, 0);
  struct iovec l[3] = {{b, P}, {b + P + 100, 50}, {b + 2 * P, P}}, r[3] = {{a, 100}, {a + P, P}, {a + 3 * P, 200}};
  is("read a page", rd(kid, l, 1, &(struct iovec){a + P, P}, 1, 0), P);
  is("the child's own", b[0], 77);
  is("and the rest", memcmp(b + 1, a + P + 1, P - 1), 0);
  is("read in pieces", rd(kid, l, 3, r, 3, 0), 100 + P + 200);
  is("first piece", memcmp(b, a, 100), 0);
  is("second starts", b[100], 77);
  is("across the local pieces", memcmp(b + P + 100, a + P + (P - 100), 50), 0);
  is("third piece", memcmp(b + 2 * P + 50, a + 3 * P, 200), 0);
  is("less room than asked", rd(kid, l + 1, 1, r, 3, 0), 50);
  is("ourselves", rd(getpid(), l, 1, &(struct iovec){a + 3 * P, 10}, 1, 0), 10);
  is("the read-only page", rd(kid, l, 1, &(struct iovec){a + 4 * P, P}, 1, 0), P);

  is("into a hole", rd(kid, (struct iovec[]){{b, 3 * P}}, 1, &(struct iovec){a + 3 * P + 10, 3 * P}, 1, 0), 2 * P - 10);
  is("a hole", rd(kid, l, 1, &(struct iovec){a + 5 * P, 10}, 1, 0), -EFAULT);
  is("PROT_NONE", rd(kid, l, 1, &(struct iovec){a + 6 * P, 10}, 1, 0), -EFAULT);
  is("a hole second", rd(kid, l, 1, (struct iovec[]){{a, 10}, {a + 5 * P, 10}, {a, 10}}, 3, 0), 10);
  is("kernel address", rd(kid, l, 1, &(struct iovec){(void *)-4096L, 10}, 1, 0), -EFAULT);
  is("kernel address second", rd(kid, l, 1, (struct iovec[]){{a, 10}, {(void *)-4096L, 10}}, 2, 0), 10);
  is("kernel address, our side", rd(kid, (struct iovec[]){{b, 10}, {(void *)-4096L, 10}}, 2, &(struct iovec){a, 20}, 1, 0), -EFAULT);
  is("bad local", rd(kid, &(struct iovec){a + 5 * P, 10}, 1, r, 1, 0), -EFAULT);
  is("local ends", rd(kid, &(struct iovec){b + 4 * P - 10, 20}, 1, r, 1, 0) > 0, 1);

  memset(b, 'A', P);
  memset(b + P, 'B', P);
  is("write", wr(kid, (struct iovec[]){{b, P - 10}, {b + P, 100}}, 2, (struct iovec[]){{a + 10, P - 10}, {a + 2 * P, 100}}, 2, 0), P - 10 + 100);
  is("write to a read-only page", wr(kid, l, 1, &(struct iovec){a + 4 * P, 10}, 1, 0), -EFAULT);
  is("write into a read-only page", wr(kid, l, 1, &(struct iovec){a + 4 * P - 5, 10}, 1, 0), 5);
  is("our own stays", a[10], 10);
  is("write to shared memory", wr(kid, l, 1, &(struct iovec){sh, 3}, 1, 0), 3);
  is("we see it", sh[2], 'A');

  is("flags", rd(kid, l, 1, r, 1, 1), -EINVAL);
  is("too many local", rd(kid, l, 1025, r, 1, 0), -EINVAL);
  is("too many remote", rd(kid, l, 1, r, 1025, 0), -EINVAL);
  is("negative length", rd(kid, l, 1, &(struct iovec){a, -1}, 1, 0), -EINVAL);
  is("negative local length", rd(kid, &(struct iovec){b, -1}, 1, r, 1, 0), -EINVAL);
  is("bad iovec", rd(kid, l, 1, (void *)(a + 5 * P), 1, 0), -EFAULT);
  is("nothing local", rd(kid, l, 0, r, 1, 0), 0);
  is("nothing local, nobody", rd(1 << 21, l, 0, r, 1, 0), 0);
  is("nothing remote, nobody", rd(1 << 21, l, 1, &(struct iovec){0, 0}, 1, 0), 0);
  is("nobody", rd(1 << 21, l, 1, r, 1, 0), -ESRCH);
  is("pid 0", rd(0, l, 1, r, 1, 0), -ESRCH);
  is("pid -1", rd(-1, l, 1, r, 1, 0), -ESRCH);

  // 見てはいけないもの
  int root = getuid() == 0;
  pid_t me = getpid(), p = fork();
  if (!p) {
    if (root && setresuid(1000, 1000, 1000)) _exit(1);
    if (!root) {
      p = fork();
      if (!p) {
        prctl(PR_SET_DUMPABLE, 0);
        if (write(up[1], "d", 1) != 1) _exit(1);
        pause();
      }
      if (read(up[0], &c, 1) != 1) _exit(1);
      me = p;
    }
    long v = rd(me, l, 1, r, 1, 0), w = wr(me, l, 1, r, 1, 0);
    if (!root) kill(p, 9);
    if (v != -EPERM || w != -EPERM) printf("  read %ld, write %ld\n", v, w);
    _exit(v != -EPERM || w != -EPERM);
  }
  int st = -1;
  waitpid(p, &st, 0);
  is("not allowed", st, 0);

  if (write(down[1], "x", 1) != 1) return 1;
  siginfo_t si;
  waitid(P_PID, kid, &si, WEXITED | WNOWAIT);
  is("a zombie", rd(kid, l, 1, r, 1, 0), -ESRCH);
  waitpid(kid, &st, 0);
  is("the child saw the writes", st, 0);
  printf("procvm: %d checks, %d bad\n", n, bad);
  return bad != 0;
}
