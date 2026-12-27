// マウントを使っている数 (Linux の mnt_count) が、数えもれも数えすぎもしないか (root で): 4 つのプロセス (1 つはスレッドも) が、2 つの bind の
// マウントのものを、開く・閉じる・写す・写しを分ける・動かす・受けつぐ・送る・cwd にする・動かす (exec)・名前を変えるあいだ、もう 1 つが
// マウントを何十も作って消す。そのあいだ umount は EBUSY で、みな終わったら、どちらも 1 回で外れる。そのあと 1 つだけ持っても EBUSY
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int bad;
#define OK(c, ...) ((c) ? (void)0 : (bad++, printf("FAIL "), printf(__VA_ARGS__), puts("")))
static const char *M[2] = {"mntcount.d/a", "mntcount.d/b"};
static char self[4096];
static volatile int stop;

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}
static long um(const char *p) { return umount2(p, 0) ? errno : 0; }

static void pass(int fd) {
  int s[2];
  if (socketpair(AF_UNIX, SOCK_DGRAM, 0, s))
    return;
  char b = 0, c[CMSG_SPACE(sizeof(int))] = {0};
  struct iovec v = {&b, 1};
  struct msghdr h = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = c, .msg_controllen = sizeof c};
  struct cmsghdr *m = CMSG_FIRSTHDR(&h);
  m->cmsg_level = SOL_SOCKET, m->cmsg_type = SCM_RIGHTS, m->cmsg_len = CMSG_LEN(sizeof fd);
  memcpy(CMSG_DATA(m), &fd, sizeof fd);
  if (sendmsg(s[0], &h, 0) == 1 && rand() % 2) {
    memset(c, 0, sizeof c);
    int got = -1;
    if (recvmsg(s[1], &h, 0) == 1 && CMSG_FIRSTHDR(&h))
      memcpy(&got, CMSG_DATA(CMSG_FIRSTHDR(&h)), sizeof got);
    close(got);
  }
  close(s[0]);
  close(s[1]);
}

static void once(unsigned *seed, int threads) {
  int r = rand_r(seed), k = r % 16, prot = PROT_READ, me = getpid();
  const char *m = M[r / 16 % 2];
  char p[128], q[128];
  snprintf(p, sizeof p, "%s/f%d", m, r / 32 % 8);
  int fd = open(p, r / 256 % 2 ? O_RDWR : O_RDONLY | O_CLOEXEC);
  if (fd < 0)
    return;
  if (k < 4) {
    for (int i = 0; i < 20; i++)
      close(open(p, O_RDONLY));
  } else if (k < 8) {
    char *a = mmap(NULL, 8 * 4096, prot, r / 512 % 2 ? MAP_PRIVATE : MAP_SHARED, fd, 0);
    if (r / 1024 % 2)
      close(fd), fd = -1;
    if (a != MAP_FAILED) {
      if (k == 5)
        mprotect(a + 4096, 4096, PROT_NONE);
      if (k == 6)
        munmap(a + 4096, 4096);
      if (k == 7) {
        char *b = mremap(a, 4 * 4096, 32 * 4096, MREMAP_MAYMOVE);
        if (b != MAP_FAILED)
          munmap(b, 32 * 4096);
      }
      munmap(a, 8 * 4096);
    }
  } else if (k < 10) {
    int d = dup(fd);
    pass(fd);
    close(d);
  } else if (k == 10 && !threads) {
    if (!chdir(m) && chdir("sub"))
      _exit(9);
    close(open("g", O_RDONLY));
    if (chdir("../../.."))
      _exit(9);
  } else if (k == 11 && !threads) {
    pid_t c = fork();
    if (!c) {
      snprintf(q, sizeof q, "%s/prog", m);
      if (r / 512 % 2)
        execl(q, "prog", "quit", (char *)0);
      _exit(0);
    }
    waitpid(c, NULL, 0);
  } else if (k == 12) {
    snprintf(p, sizeof p, "%s/r%d.%d", m, me, threads);
    snprintf(q, sizeof q, "%s.x", p);
    if (!mkdir(p, 0755)) {
      snprintf(p + strlen(p), 8, "/h");
      int h = open(p, O_CREAT | O_RDWR, 0600);
      void *a = h < 0 ? MAP_FAILED : mmap(NULL, 4096, prot, MAP_PRIVATE, h, 0);
      p[strlen(p) - 2] = 0;
      OK(!rename(p, q), "rename: %d", errno);
      if (a != MAP_FAILED)
        munmap(a, 4096);
      close(h);
      strcat(strcpy(p, q), "/h");
      unlink(p);
      rmdir(q);
    }
  } else if (k == 13) {
    snprintf(p, sizeof p, "/proc/self/fd/%d", fd);
    close(open(p, O_PATH));
    close(openat(AT_FDCWD, m, O_DIRECTORY | O_RDONLY));
  }
  if (fd >= 0)
    close(fd);
}
static void *loop(void *a) {
  unsigned seed = getpid() * 31 + (long)a;
  while (!stop)
    once(&seed, (long)a);
  return NULL;
}
static void quit(int s) {
  (void)s;
  stop = 1;
}
// マウントを何十も作って消す (数の表が大きくなる、番号の場所を使いなおす)。ふつうに外すのと、使ったまま外す (MNT_DETACH) のと
static void churn(void) {
  char p[128];
  for (int i = 0; i < 90; i++) {
    snprintf(p, sizeof p, "mntcount.d/c%d", i);
    mkdir(p, 0755);
  }
  while (!stop) {
    for (int i = 0; i < 90; i++) {
      snprintf(p, sizeof p, "mntcount.d/c%d", i);
      if (mount(M[0], p, NULL, MS_BIND, NULL))
        OK(0, "bind %d: %d", i, errno);
    }
    for (int i = 0; i < 90; i++) {
      snprintf(p, sizeof p, "mntcount.d/c%d/f1", i);
      int fd = i % 3 ? -1 : open(p, O_RDONLY);
      *strrchr(p, '/') = 0;
      if (i % 3)
        OK(!um(p), "umount %d: %d", i, errno);
      else {
        OK(um(p) == EBUSY, "umount %d with a file open: %d", i, errno);
        OK(!umount2(p, MNT_DETACH), "detach %d: %d", i, errno);
        char b;
        OK(read(fd, &b, 1) == 1, "read after detach: %d", errno);
      }
      close(fd);
    }
  }
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  if (argc > 1 && !strcmp(argv[1], "quit"))
    return 0;
  if (getuid() != 0) {
    printf("mntcount: not root, skipped\n");
    return 0;
  }
  OK(!unshare(CLONE_NEWNS) && !mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL), "unshare: %d", errno);
  if (readlink("/proc/self/exe", self, sizeof self - 1) < 0)
    return 1;
  mkdir("mntcount.d", 0755);
  mkdir("mntcount.d/src", 0755);
  mkdir("mntcount.d/src/sub", 0755);
  static char page[32 * 4096];
  for (int i = 0; i < 9; i++) {
    char p[64];
    snprintf(p, sizeof p, i < 8 ? "mntcount.d/src/f%d" : "mntcount.d/src/sub/g", i);
    int fd = open(p, O_CREAT | O_RDWR | O_TRUNC, 0644);
    OK(write(fd, page, sizeof page) == sizeof page, "write: %d", errno);
    close(fd);
  }
  int in = open(self, O_RDONLY), out = open("mntcount.d/src/prog", O_CREAT | O_WRONLY | O_TRUNC, 0755);
  for (ssize_t n; (n = read(in, page, sizeof page)) > 0;)
    OK(write(out, page, n) == n, "copy: %d", errno);
  close(in);
  close(out);
  for (int i = 0; i < 2; i++) {
    mkdir(M[i], 0755);
    OK(!mount("mntcount.d/src", M[i], NULL, MS_BIND, NULL), "bind: %d", errno);
  }

  signal(SIGTERM, quit);
  pid_t c[5];
  for (long i = 0; i < 5; i++)
    if (!(c[i] = fork())) {
      pthread_t t;
      if (i == 4)
        churn();
      else if (i == 3) {
        pthread_create(&t, NULL, loop, (void *)2);
        loop((void *)1);
        pthread_join(t, NULL);
      } else
        loop(0);
      _exit(!!bad);
    }
  // だれかが持っているあいだは外れない (自分も 1 つ持つので、いつも EBUSY)
  int hold[2] = {open("mntcount.d/a/f0", O_RDONLY), open("mntcount.d/b/f0", O_RDONLY)};
  int n = 0;
  for (double end = now() + 6; now() < end; n++, usleep(2000))
    OK(um(M[n % 2]) == EBUSY, "umount while in use: %d", errno);
  for (int i = 0; i < 5; i++)
    kill(c[i], SIGTERM);
  for (int i = 0, st; i < 5; i++) {
    waitpid(c[i], &st, 0);
    OK(st == 0, "worker %d: %#x", i, st);
  }

  for (int i = 0; i < 2; i++) {
    OK(um(M[i]) == EBUSY, "umount %s with only our file: %d", M[i], errno);
    close(hold[i]);
    void *a = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, hold[i] = open(i ? "mntcount.d/b/f1" : "mntcount.d/a/f1", O_RDONLY), 0);
    close(hold[i]);
    OK(um(M[i]) == EBUSY, "umount %s with only a mapping: %d", M[i], errno);
    munmap(a, 4096);
    OK(!um(M[i]), "umount %s when nobody uses it: %d", M[i], errno);
  }
  for (int i = 0; i < 90; i++) {
    char p[64];
    snprintf(p, sizeof p, "mntcount.d/c%d", i);
    rmdir(p);
    snprintf(p, sizeof p, "mntcount.d/src/f%d", i);
    unlink(p);
  }
  unlink("mntcount.d/src/prog");
  unlink("mntcount.d/src/sub/g");
  rmdir("mntcount.d/src/sub");
  rmdir(M[0]);
  rmdir(M[1]);
  OK(!rmdir("mntcount.d/src") && !rmdir("mntcount.d"), "cleanup: %d", errno);
  printf("mntcount: %d tries, %d failed\n", n, bad);
  return !!bad;
}
