// ほかの CPU の TLB の掃除 (x86_64 は kernel/src/arch/x86_64/smpboot.rs の shootdown) のたしかめ。スレッドがほかの CPU で同じ
// ページに書きつづけるあいだに、写しを変える。もどったあとに、古い写しのままの書きこみが見えないこと:
//   protect  mprotect で読むだけにしたら、そのあと中身は変わらない (書き手は SIGSEGV で止まる)。書けるようにもどす
//   unmap    munmap したページの物理のページを、ほかの番地の新しい領域が使う。その中身は変わらない
//   fork     書き手が走っているまま fork。子の写しは、fork のときの中身のまま変わらない (親は写して書きつづける)
//   tables   2 MiB をこえる領域 (ページ表のページごと外れる) を作っては外すあいだに、ほかのスレッドがシステムコールを
//            くりかえす。どの領域も、はじめは 0 で、書いた印は変わらない
//   both     fork のあと、2 つのスレッドが同時に、べつべつのページに書く (どちらも新しいページに写る)。両方を読みつづける
//            スレッドは、書いたという知らせのあとに、古いページの中身を読まない (2 つの掃除の頼みが重なっても、どちらも済む)
// CPU が 1 つでも通る (そのときは、掃除はためしていない)。1 行に ok NAME か FAIL NAME、おしまいに tlbrace: N failed
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PG 4096
#define WRITERS 3

static int fails;
// 書き手が書くところ (ページごとに、書き手ごとの 8 バイト)。gen が変わるまで、SIGSEGV になった書き手は待つ
static volatile uint64_t *volatile target;
static volatile int stop, gen;
static volatile long faults, writes;

static void check(const char *name, int bad, int rounds) {
  printf("%s %s (%d rounds, %ld writers stopped)%s\n", bad ? "FAIL" : "ok", name, rounds, faults, bad ? ": a stale translation was used" : "");
  fails += bad != 0;
  faults = 0;
}

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static void spin(int us) {
  double e = now() + us / 1e6;
  while (now() < e)
    ;
}

static void on_segv(int s) {
  (void)s;
  int g = gen;
  __atomic_fetch_add(&faults, 1, __ATOMIC_RELAXED);
  while (gen == g && !stop)
    usleep(10);
}

static void *writer(void *a) {
  long me = (long)a;
  for (uint64_t n = 1; !stop; n++) {
    volatile uint64_t *p = target;
    if (p)
      p[me * 8] = n;
    if (n % 1024 == 0)
      __atomic_fetch_add(&writes, 1, __ATOMIC_RELAXED);
  }
  return NULL;
}

static pthread_t th[WRITERS];
static void start(void *(*f)(void *)) {
  stop = 0;
  for (long i = 0; i < WRITERS; i++)
    pthread_create(&th[i], NULL, f, (void *)i);
}
static void finish(void) {
  stop = 1;
  for (int i = 0; i < WRITERS; i++)
    pthread_join(th[i], NULL);
  target = NULL;
}

static void *map(size_t len) {
  void *p = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  if (p == MAP_FAILED) {
    perror("mmap");
    exit(2);
  }
  return p;
}

// us のあいだ、書き手の 8 バイトたちが変わらないか
static int changes(volatile uint64_t *p, int us) {
  uint64_t v[WRITERS];
  for (int i = 0; i < WRITERS; i++)
    v[i] = p[i * 8];
  spin(us);
  int bad = 0;
  for (int i = 0; i < WRITERS; i++)
    bad |= v[i] != p[i * 8];
  return bad;
}

static void run_protect(double secs) {
  uint64_t *p = map(PG);
  *p = 1;
  target = p;
  start(writer);
  int bad = 0, n = 0;
  for (double e = now() + secs; now() < e; n++) {
    mprotect(p, PG, PROT_READ);
    bad += changes(p, 20);
    mprotect(p, PG, PROT_READ | PROT_WRITE);
    gen++;
    spin(20);
  }
  finish();
  munmap(p, PG);
  check("protect", bad, n);
}

static void run_unmap(double secs) {
  int bad = 0, n = 0;
  uint64_t *p = map(PG);
  *p = 1;
  target = p;
  start(writer);
  for (double e = now() + secs; now() < e; n++) {
    munmap(p, PG);
    // 外したばかりのページが、ここに来やすい
    uint64_t *q[4];
    for (int i = 0; i < 4; i++) {
      q[i] = mmap((char *)0x700000000000 - (i + 1) * 16 * PG, PG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
      if (q[i] == MAP_FAILED)
        q[i] = map(PG);
      memset(q[i], 0x55, PG);
    }
    spin(20);
    for (int i = 0; i < 4; i++)
      for (int k = 0; k < PG / 8; k++)
        bad += q[i][k] != 0x5555555555555555;
    // もとの番地に (書き手はそこで待っている)
    if (mmap(p, PG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0) == MAP_FAILED) {
      perror("mmap fixed");
      exit(2);
    }
    gen++;
    spin(10);
    for (int i = 0; i < 4; i++)
      munmap(q[i], PG);
  }
  finish();
  munmap(p, PG);
  check("unmap", bad, n);
}

static void run_fork(double secs) {
  uint64_t *p = map(PG);
  *p = 1;
  target = p;
  start(writer);
  int bad = 0, n = 0;
  for (double e = now() + secs; now() < e; n++) {
    pid_t c = fork();
    if (c == 0)
      _exit(changes(p, 200));
    int s = 0;
    waitpid(c, &s, 0);
    bad += s != 0;
  }
  finish();
  munmap(p, PG);
  check("fork", bad, n);
}

static void *caller(void *a) {
  (void)a;
  // カーネルの中にいることが多いように
  while (!stop) {
    getppid();
    usleep(0);
  }
  return NULL;
}

static void run_tables(double secs) {
  start(caller);
  int bad = 0, n = 0;
  size_t len = 6 << 20;
  for (double e = now() + secs; now() < e; n++) {
    uint64_t *p = map(len);
    for (size_t k = 0; k < len / 8; k += 64 * PG / 8) {
      bad += p[k] != 0;
      p[k] = k ^ n;
    }
    for (size_t k = 0; k < len / 8; k += 64 * PG / 8)
      bad += p[k] != (k ^ n);
    munmap(p, len);
  }
  finish();
  check("tables", bad, n);
}

// both: 知らせ (fork で分かれないページ)。go は回の番号、told[i] は i 番めのページに書いたと知らせた回
struct both {
  volatile long go, told[2];
};
static struct both *bo;
static volatile uint64_t *bp[2];
static volatile long stale;

static void *both_writer(void *a) {
  long me = (long)a, n = 0;
  while (!stop) {
    if (bo->go == n)
      continue;
    n = bo->go;
    *bp[me] = n;
    __atomic_store_n(&bo->told[me], n, __ATOMIC_SEQ_CST);
  }
  return NULL;
}

static void *both_reader(void *a) {
  (void)a;
  while (!stop)
    for (int i = 0; i < 2; i++) {
      long t = __atomic_load_n(&bo->told[i], __ATOMIC_SEQ_CST);
      if ((long)*bp[i] < t)
        __atomic_fetch_add(&stale, 1, __ATOMIC_RELAXED);
    }
  return NULL;
}

static void run_both(double secs) {
  bo = mmap(NULL, PG, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  char *m = map(64 * PG);
  bp[0] = (void *)(m + 3 * PG), bp[1] = (void *)(m + 47 * PG);
  *bp[0] = *bp[1] = 0;
  stop = 0;
  pthread_t t[3];
  pthread_create(&t[0], NULL, both_writer, (void *)0);
  pthread_create(&t[1], NULL, both_writer, (void *)1);
  pthread_create(&t[2], NULL, both_reader, NULL);
  int n = 0;
  for (double e = now() + secs; now() < e;) {
    // 子がいるあいだは、2 つのページは親と子で同じもの
    pid_t c = fork();
    if (c == 0)
      for (;;)
        pause();
    if (c < 0) {
      perror("fork");
      exit(2);
    }
    usleep(50); // 読み手が、読むだけの写しを TLB に入れるまで
    bo->go = ++n;
    while (bo->told[0] != n || bo->told[1] != n)
      usleep(10);
    spin(20);
    kill(c, SIGKILL);
    waitpid(c, NULL, 0);
  }
  stop = 1;
  for (int i = 0; i < 3; i++)
    pthread_join(t[i], NULL);
  int bad = stale != 0;
  munmap(m, 64 * PG);
  check("both", bad, n);
}

int main(int c, char **v) {
  double secs = c > 1 ? atof(v[1]) : 1.5;
  struct sigaction sa = {.sa_handler = on_segv};
  sigaction(SIGSEGV, &sa, NULL);
  setvbuf(stdout, NULL, _IONBF, 0);
  run_protect(secs);
  run_unmap(secs);
  run_fork(secs);
  run_tables(secs);
  run_both(secs);
  printf("tlbrace: %d failed\n", fails);
  return fails != 0;
}
