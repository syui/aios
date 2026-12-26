// SysRq (kernel/src/sysrq.rs、Linux の drivers/tty/sysrq.c)。
//   sysrq              /proc/sysrq-trigger と /proc/sys/kernel/sysrq
//   sysrq keys DEV     DEV (/dev/input/eventN) に来たキーを「key 番号/値」で書きつづける (test/sysrq.py)
//   sysrq writer FILE MAP   FILE に足しつづけ、MAP の写し (MAP_SHARED) にも書く。書けなくなったら「writer: errno N」と「writer: signal N」
//   sysrq rt           SCHED_FIFO で眠りつづける
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <sched.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;
#define CHECK(name, cond) do { \
  int c_ = (cond), e_ = errno; \
  if (!c_) bad++; \
  printf("%s %s", c_ ? "ok" : "FAIL", name); \
  if (!c_) printf(" (errno %d)", e_); \
  puts(""); \
} while (0)

#define TRIGGER "/proc/sysrq-trigger"
#define ENABLE "/proc/sys/kernel/sysrq"
#define PRINTK "/proc/sys/kernel/printk"

static int put(const char *path, const char *s) {
  int fd = open(path, O_WRONLY);
  if (fd < 0) return -errno;
  int n = write(fd, s, strlen(s));
  int e = errno;
  close(fd);
  return n < 0 ? -e : n;
}

static int num(const char *path) {
  char b[64] = "";
  int fd = open(path, O_RDONLY);
  if (fd < 0) return -1;
  int n = read(fd, b, sizeof b - 1);
  close(fd);
  return n > 0 ? atoi(b) : -1;
}

static int log_fd;

// これから先の記録に、word のある行が出るか
static void mark(void) {
  if (log_fd > 0) close(log_fd);
  log_fd = open("/dev/kmsg", O_RDONLY | O_NONBLOCK);
  lseek(log_fd, 0, SEEK_END);
}

static int logged(const char *word) {
  char b[9000];
  for (int i = 0; i < 100; i++) {
    int n;
    while ((n = read(log_fd, b, sizeof b - 1)) > 0 || (n < 0 && errno == EPIPE)) {
      if (n > 0 && (b[n] = 0, strstr(b, word))) return 1;
    }
    usleep(20000);
  }
  return 0;
}

static int keys(const char *dev) {
  struct input_event e;
  int fd = open(dev, O_RDONLY);
  if (fd < 0) return 1;
  puts("keys: ready");
  while (read(fd, &e, sizeof e) == sizeof e)
    if (e.type == EV_KEY) printf("key %d/%d\n", e.code, e.value);
  return 0;
}

static sigjmp_buf back;

static void bus(int sig) { siglongjmp(back, sig); }

static int writer(const char *file, const char *map) {
  int fd = open(file, O_CREAT | O_WRONLY | O_APPEND, 0644), m = open(map, O_CREAT | O_RDWR, 0644);
  if (fd < 0 || m < 0 || ftruncate(m, 4 << 20)) return 1;
  char *p = mmap(0, 4 << 20, PROT_READ | PROT_WRITE, MAP_SHARED, m, 0), line[32];
  if (p == MAP_FAILED) return 1;
  signal(SIGBUS, bus);
  puts("writer: ready");
  for (int i = 0;; i++) {
    int n = snprintf(line, sizeof line, "%07d\n", i);
    // 読むだけになったあと、写しのきれいなページに書くと SIGBUS (Linux の ext4_page_mkwrite)
    if (!sigsetjmp(back, 1)) memset(p + (i % 1024) * 4096, i, 4096);
    if (write(fd, line, n) != n) {
      printf("writer: errno %d after %d lines\n", errno, i);
      int sig = sigsetjmp(back, 1);
      if (!sig)
        for (int k = 0; k < 1024; k++) p[k * 4096] = 1;
      printf("writer: signal %d for the map\n", sig);
      pause();
    }
    usleep(2000);
  }
}

int main(int n, char **v) {
  setvbuf(stdout, 0, _IOLBF, 0);
  if (n > 2 && !strcmp(v[1], "keys")) return keys(v[2]);
  if (n > 3 && !strcmp(v[1], "writer")) return writer(v[2], v[3]);
  if (n > 1 && !strcmp(v[1], "rt")) {
    struct sched_param sp = {.sched_priority = 5};
    if (sched_setscheduler(0, SCHED_FIFO, &sp)) return 1;
    puts("rt: ready");
    for (;;) pause();
  }
  struct stat st;
  char c;
  CHECK("/proc/sysrq-trigger: 0200, of root", !stat(TRIGGER, &st) && st.st_mode == (S_IFREG | 0200) && !st.st_uid);
  int fd = open(TRIGGER, O_RDONLY);
  CHECK("reading it: EIO", fd >= 0 && read(fd, &c, 1) < 0 && errno == EIO);
  close(fd);

  int was = num(ENABLE), level = num(PRINTK);
  CHECK("/proc/sys/kernel/sysrq: a number", was >= 0);
  CHECK("a letter is not one", put(ENABLE, "x") == -EINVAL && num(ENABLE) == was);
  CHECK("a set of bits", put(ENABLE, "438\n") == 4 && num(ENABLE) == 438);

  mark();
  CHECK("h: a list of what it can do", put(TRIGGER, "h\n") == 2 && logged("sysrq: HELP : loglevel(0-9) reboot(b) crash(c) "));
  CHECK("5: the level of the console", put(TRIGGER, "5") == 1 && num(PRINTK) == 5 && logged("sysrq: Loglevel set to 5"));
  // /proc/sysrq-trigger は、許すものの印を見ない
  put(ENABLE, "0");
  CHECK("also with sysrq turned off", put(TRIGGER, "6") == 1 && num(PRINTK) == 6);
  CHECK("only the first letter", put(TRIGGER, "47") == 2 && num(PRINTK) == 4);
  CHECK("_: every letter", put(TRIGGER, "_h7") == 3 && num(PRINTK) == 7 && logged("sysrq: HELP"));
  CHECK("m: the memory", put(TRIGGER, "m") == 1 && logged("sysrq: Show Memory") && logged("Mem-Info"));
  CHECK("l: the CPUs", put(TRIGGER, "l") == 1 && logged("CPU0"));
  CHECK("w: who waits for a disk", put(TRIGGER, "w") == 1 && logged("sysrq: Show Blocked State"));
  CHECK("s: writes back", put(TRIGGER, "s") == 1 && logged("sysrq: Emergency Sync") && logged("Emergency Sync complete"));

  // n: 実時間のものと、負の nice のものが、ふつうに
  int go[2];
  if (pipe(go)) return 1;
  pid_t rt = fork();
  if (!rt) {
    struct sched_param sp = {.sched_priority = 7};
    int r = sched_setscheduler(0, SCHED_FIFO, &sp);
    if (write(go[1], r ? "-" : "+", 1) != 1) _exit(1);
    for (;;) pause();
  }
  pid_t nice_one = fork();
  if (!nice_one) {
    int r = nice(-5);
    if (write(go[1], r == -5 ? "+" : "-", 1) != 1) _exit(1);
    for (;;) pause();
  }
  char ready[2];
  int both = read(go[0], ready, 1) == 1 && read(go[0], ready + 1, 1) == 1 && ready[0] == '+' && ready[1] == '+';
  struct sched_param sp;
  char stat_of[64], b[512] = "";
  put(TRIGGER, "n");
  CHECK("n: a SCHED_FIFO process is an ordinary one now", both && sched_getscheduler(rt) == SCHED_OTHER && !sched_getparam(rt, &sp) && !sp.sched_priority);
  snprintf(stat_of, sizeof stat_of, "/proc/%d/stat", nice_one);
  fd = open(stat_of, O_RDONLY);
  int got = read(fd, b, sizeof b - 1), pr = 0, ni = -1;
  char *q = got > 0 ? strrchr(b, ')') : 0;
  if (q) sscanf(q + 2, "%*c %*d %*d %*d %*d %*d %*u %*u %*u %*u %*u %*u %*u %*d %*d %d %d", &pr, &ni);
  CHECK("n: and a nice of -5 is 0", ni == 0);
  kill(rt, SIGKILL);
  kill(nice_one, SIGKILL);
  while (wait(0) > 0) {}

  pid_t p = fork();
  if (!p) {
    if (setgid(1000) || setuid(1000)) _exit(2);
    _exit(!(open(TRIGGER, O_WRONLY) < 0 && errno == EACCES && open(ENABLE, O_WRONLY) < 0 && errno == EACCES));
  }
  int how;
  waitpid(p, &how, 0);
  CHECK("others may not", how == 0);
  char old[16];
  snprintf(old, sizeof old, "%d", was);
  put(ENABLE, old);
  snprintf(old, sizeof old, "%d", level);
  put(TRIGGER, old);
  printf("sysrq: %d failed\n", bad);
  return bad;
}
