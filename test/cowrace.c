// スレッドのあるプロセスの fork とコピーオンライト (カーネル: vm.rs の fast_fault と fault_page): 写しおわったページに書いたものが、
// 消えないこと。PTE を新しいページにしてから TLB を消すと、消しおわるまで、新しいページに書いたスレッドが、つぎに古いページを
// 読める (Linux の wp_page_copy が直した穴。aarch64 の break-before-make)。musl の malloc が、3 回に 1 回ほどこわれた
//   cowrace [SECS] [PAGES]   書くスレッド 2〜4 つが、同じページの自分の 8 バイトを数えつづけ、ほかのスレッドが fork しつづける。
//   もどった数 (自分の書いたものが消えた) と、子の書いたものが見えた数。pipe への write(2) と read(2) (カーネルが読み書きする) も。
//   おしまいは、書いたと知らせた (pub) ものを、ほかのスレッドが読む: 知らせより古い値が見えないこと
#define _GNU_SOURCE
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CHILD 0xdead00000000ul
static volatile int stop;
static _Atomic unsigned long lost, leaked, forks, turns;
static volatile uint64_t *mem;
static int pages = 1, writes, sys;

static uint64_t *word(int p, long i) { return (uint64_t *)mem + p * 512 + i; }

static void see(uint64_t v, uint64_t want, const char *how, long i) {
  if (v == want)
    return;
  if ((v >= CHILD ? leaked++ : lost++) < 3)
    printf("  %s %ld: %#lx want %#lx\n", how, i, (long)v, (long)want);
}

static void *writer(void *a) {
  long i = (long)a, n = 0;
  uint64_t mine[16] = {0}, got;
  int fd[2];
  if (pipe(fd))
    return 0;
  while (!stop) {
    for (int p = 0; p < pages; p++) {
      volatile uint64_t *w = word(p, i);
      see(*w, mine[p], "writer", i);
      *w = ++mine[p];
      if (sys && n % 4 == 0) {
        // カーネルが読む (write) と、カーネルが書く (read)
        if (write(fd[1], (void *)w, 8) != 8 || read(fd[0], &got, 8) != 8)
          break;
        see(got, mine[p], "write(2)", i);
        ++mine[p];
        if (write(fd[1], &mine[p], 8) != 8 || read(fd[0], (void *)w, 8) != 8)
          break;
      }
    }
    n++;
  }
  turns += n;
  return 0;
}

// 読まずに書いて、書いたと知らせる
static uint64_t *pub;
static void *teller(void *a) {
  long i = (long)a, n = 0;
  while (!stop) {
    __atomic_store_n(word(0, i), ++n, __ATOMIC_RELEASE);
    __atomic_store_n(pub + i * 16, n, __ATOMIC_RELEASE);
  }
  turns += n;
  return 0;
}

static void *reader(void *a) {
  while (!stop)
    for (int i = 0; i < 2; i++) {
      uint64_t told = __atomic_load_n(pub + i * 16, __ATOMIC_ACQUIRE), v = __atomic_load_n(word(0, i), __ATOMIC_ACQUIRE);
      if (v < told && lost++ < 3)
        printf("  reader: %#lx, but %#lx was told\n", (long)v, (long)told);
    }
  return 0;
}

static void *forker(void *a) {
  while (!stop) {
    pid_t p = syscall(SYS_clone, 17, 0, 0, 0, 0);
    if (p == 0) {
      if (writes)
        for (int q = 0; q < pages; q++)
          for (int i = 0; i < 4; i++)
            *(volatile uint64_t *)word(q, i) = CHILD;
      syscall(SYS_exit_group, 0);
    }
    if (p > 0)
      waitpid(p, 0, 0);
    forks++;
  }
  return 0;
}

static int run(int nw, int nf, double secs, int tell) {
  pthread_t t[8];
  lost = leaked = forks = turns = stop = 0;
  memset((void *)mem, 0, 16 * 4096);
  memset(pub, 0, 4096);
  for (long i = 0; i < nw; i++)
    pthread_create(&t[i], 0, !tell ? writer : i < 2 ? teller : reader, (void *)i);
  for (int i = 0; i < nf; i++)
    pthread_create(&t[nw + i], 0, forker, 0);
  nanosleep(&(struct timespec){(time_t)secs, (long)(secs * 1e9) % 1000000000}, 0);
  stop = 1;
  for (int i = 0; i < nw + nf; i++)
    pthread_join(t[i], 0);
  int bad = lost + leaked;
  printf("%s %d writers, %d forkers, %d pages%s%s%s: %s\n", bad ? "FAIL" : "ok", tell ? 2 : nw, nf, pages, writes ? ", the child writes" : "", sys ? ", by the kernel too" : "", tell ? ", seen from another thread" : "", bad ? "" : "nothing lost");
  if (bad || getenv("V"))
    printf("  %lu forks, %lu turns, %lu lost, %lu seen from a child\n", forks, turns, lost, leaked);
  fflush(stdout);
  return bad != 0;
}

int main(int c, char **v) {
  double secs = c > 1 ? atof(v[1]) : 1;
  mem = mmap(0, 16 * 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  pub = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  int bad = run(2, 1, secs, 0);
  bad += run(4, 2, secs, 0);
  writes = 1;
  bad += run(2, 1, secs, 0);
  pages = 8;
  bad += run(3, 2, secs, 0);
  sys = 1, pages = 2;
  bad += run(3, 1, secs, 0);
  sys = writes = 0, pages = 1;
  bad += run(3, 1, secs, 1);
  printf("cowrace: %d failed\n", bad);
  return bad != 0;
}
