// /dev/kmsg (Linux の kernel/printk/printk.c の devkmsg_*。aios は kernel/src/devkmsg.rs): 書いた 1 行が、優先度と番号と時刻と
// いっしょに読めること、頭の <N>、writev、長さ、字でないもの、lseek、poll、書きすぎ、読んでよい人。Linux は、改行で終わらない行を
// 次の行が来るまで見せない (LOG_CONT) ので、どれも改行で終える。
// test/ldiff.sh --root devkmsg で Linux とくらべる。CI (vm-ctests) では、出したものの合計が Linux のもの (LINUX) とちがえば 1
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/klog.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define E(r) ((r) < 0 ? errno : 0)
/* Linux 7.3.9 が出したものの合計 (FNV-1a) */
#define LINUX 0x9fafacfdu
static unsigned sum = 2166136261u;
static void out(const char *fmt, ...) {
  static char b[16384];
  va_list a;
  va_start(a, fmt);
  vsnprintf(b, sizeof b, fmt, a);
  va_end(a);
  fputs(b, stdout);
  for (char *p = b; *p; p++) sum = (sum ^ (unsigned char)*p) * 16777619u;
}
#define printf out
static char tag[32];
static unsigned long long last, when;

/* f から、自分の印のある次の行を読んで出す (ほかの行はとばす) */
static void next(const char *what, int f) {
  char b[8192];
  for (;;) {
    long n = read(f, b, sizeof b - 1);
    if (n < 0 && errno == EPIPE) continue;
    if (n < 0) { printf("%s: errno %d\n", what, errno); return; }
    b[n] = 0;
    char *t = strstr(b, tag);
    if (!t) continue;
    unsigned prio; unsigned long long seq, us; int at = 0;
    if (sscanf(b, "%u,%llu,%llu,-%n", &prio, &seq, &us, &at) != 3 || !at) { printf("%s: odd: %s", what, b); return; }
    char *semi = strchr(b, ';');
    printf("%s: prio %u, seq %s, time %s, before the text \"%.*s\", text \"%s", what, prio, seq > last ? "up" : "not up", us >= when ? "up" : "not up",
           (int)(t - semi - 1), semi + 1, t + strlen(tag));
    last = seq; when = us;
    return;
  }
}

static void say(int f, const char *fmt) {
  char b[4096];
  int n = snprintf(b, sizeof b, fmt, tag);
  long r = write(f, b, n);
  printf("write %d: %s\n", n - (int)strlen(tag), r == n ? "all" : r < 0 ? strerror(errno) : "short");
}

static void set(const char *v) {
  int f = open("/proc/sys/kernel/printk_devkmsg", O_WRONLY);
  char line[32];
  long r = write(f, line, sprintf(line, "%s\n", v));
  int e = E(r);
  char b[32] = "";
  close(f);
  f = open("/proc/sys/kernel/printk_devkmsg", O_RDONLY);
  if (read(f, b, sizeof b - 1) < 0) strcpy(b, "?\n");
  close(f);
  printf("printk_devkmsg \"%s\": errno %d, now %s", v, e, b);
}

int main(void) {
  setvbuf(stdout, 0, _IOLBF, 0);
  signal(SIGPIPE, SIG_IGN);
  const char *P = "/dev/kmsg";
  struct stat st;
  if (stat(P, &st)) { printf("stat: errno %d\n", errno); return 1; }
  printf("stat: %o %u:%u uid %u gid %u\n", st.st_mode, major(st.st_rdev), minor(st.st_rdev), st.st_uid, st.st_gid);
  snprintf(tag, sizeof tag, "devkmsg-%d-%ld", (int)getpid(), (long)time(0) % 100000);
  set("on");

  int r = open(P, O_RDONLY | O_NONBLOCK), w = open(P, O_WRONLY);
  printf("open: %d %d\n", r >= 0, w >= 0);
  printf("lseek end: %lld\n", (long long)lseek(r, 0, SEEK_END));
  struct pollfd p = {r, POLLIN | POLLOUT, 0};
  int n = poll(&p, 1, 0);
  printf("poll with nothing: %d %#x\n", n, p.revents);
  char b[8192];
  printf("read with nothing: errno %d\n", E(read(r, b, sizeof b)));

  say(w, "%s plain\n");
  n = poll(&p, 1, 1000);
  printf("poll: %d %#x\n", n, p.revents);
  next("plain", r);
  say(w, "<3>%s level 3\n");          next("level 3", r);
  say(w, "<30>%s daemon.info\n");   next("daemon.info", r);
  say(w, "<14>%s user.info\n");     next("user.info", r);
  say(w, "<>%s empty\n");           next("empty", r);
  say(w, "<3 >%s not a level\n");   next("not a level", r);
  say(w, "<4096>%s big\n");         next("big", r);
  say(w, "%s tab\there \\ back \x01 \xe3\x81\x82 \x7f~\n"); next("bytes", r);
  struct iovec v[3] = {{"<5>", 3}, {tag, strlen(tag)}, {" from two\n", 10}};
  printf("writev: %s\n", writev(w, v, 3) == (long)(13 + strlen(tag)) ? "all" : "not all");
  next("writev", r);
  char nul[64];
  int k = sprintf(nul, "%s until", tag);
  memcpy(nul + k, "\n\0here\n", 7);
  printf("write with a NUL: %s\n", write(w, nul, k + 7) == k + 7 ? "all" : "not all");
  next("NUL", r);

  static char big[2000];
  memset(big, 'x', sizeof big);
  memcpy(big, tag, strlen(tag));
  big[1022] = '\n';
  big[1023] = 0;
  printf("write 1024: %ld\n", (long)write(w, big, 1024));
  long got = 0;
  while ((got = read(r, b, sizeof b)) > 0 && !memmem(b, got, tag, strlen(tag)));
  printf("read it: %ld x\n", got > 0 ? (long)(b + got - 1 - strchr(b, ';') - 1) : -(long)errno);
  printf("write 1025: errno %d\n", E(write(w, big, 1025)));
  printf("write 0: %ld\n", (long)write(w, big, 0));
  say(w, "%s end of it\n");

  /* 入れ物が小さい: EINVAL で、その行はとばす */
  lseek(r, 0, SEEK_END);
  say(w, "%s small\n");
  say(w, "%s after\n");
  printf("read 5: errno %d\n", E(read(r, b, 5)));
  next("after a short read", r);
  printf("read: errno %d\n", E(read(r, b, sizeof b)));

  /* 番号は、開いた人によらない */
  int r2 = open(P, O_RDONLY | O_NONBLOCK);
  unsigned long long keep = last;
  last = 0; when = 0;
  while ((got = read(r2, b, sizeof b - 1)) > 0 || (got < 0 && errno == EPIPE)) {
    if (got < 0) continue;
    b[got] = 0;
    if (strstr(b, tag) && strstr(b, " after")) sscanf(b, "%*u,%llu", &last);
  }
  printf("another reader: the same number %d, then errno %d\n", last == keep, errno);

  printf("lseek 1: errno %d\n", E(lseek(r, 1, SEEK_SET)));
  printf("lseek cur: errno %d\n", E(lseek(r, 0, SEEK_CUR)));
  printf("lseek hole: errno %d\n", E(lseek(r, 0, SEEK_HOLE)));
  printf("lseek start: %lld, ", (long long)lseek(r, 0, SEEK_SET));
  got = read(r, b, sizeof b);
  printf("read %s\n", got > 0 || (got < 0 && errno == EPIPE) ? "something" : "nothing");
  say(w, "%s old\n");
  printf("clear: %d\n", klogctl(5, 0, 0));
  say(w, "%s new\n");
  printf("lseek data: %lld\n", (long long)lseek(r, 0, SEEK_DATA));
  last = 0; when = 0;
  next("after clear", r);

  /* syslog(2) と同じ優先度 */
  say(w, "<27>%s for syslog\n");
  static char all[1 << 20];
  int m = klogctl(3, all, sizeof all - 1);
  char *t = m > 0 ? strstr(all, " for syslog") : 0;
  while (t && t > all && t[-1] != '\n') t--;
  printf("syslog: %.4s\n", t ? t : "none");

  /* 書きすぎ: 5 秒に 10 こまで (開いたものごと) */
  set("ratelimit");
  int w2 = open(P, O_WRONLY);
  lseek(r, 0, SEEK_END);
  int all_ok = 1;
  for (int i = 0; i < 15; i++) {
    k = sprintf(nul, "%s many\n", tag);
    if (write(w2, nul, k) != k) all_ok = 0;
  }
  int kept = 0, told = 0;
  close(w2);
  usleep(100000);
  while ((got = read(r, b, sizeof b - 1)) > 0) {
    b[got] = 0;
    kept += !!strstr(b, tag);
    told += !!strstr(b, "5 output lines suppressed due to ratelimiting");
  }
  printf("15 writes: %s, kept %d, told %d\n", all_ok ? "all took" : "not all took", kept, told);
  set("off");
  printf("write when off: %s\n", write(w, nul, k) == k ? "taken" : "not taken");
  printf("open when off: errno %d\n", E(open(P, O_WRONLY)));
  set("no");
  set("on");

  /* 読んでよい人 */
  int d = open("/proc/sys/kernel/dmesg_restrict", O_RDWR);
  char was = '0';
  if (pread(d, &was, 1, 0) != 1) was = '0';
  for (int on = 1; on >= 0; on--) {
    if (pwrite(d, on ? "1" : "0", 1, 0) != 1) printf("dmesg_restrict: errno %d\n", errno);
    fflush(stdout);
    if (!fork()) {
      if (setgid(1000) || setuid(1000)) _exit(99);
      int no = open(P, O_RDONLY) < 0 && errno == EPERM;
      no |= (open(P, O_WRONLY) < 0 && errno == EACCES) << 1;
      _exit(no | (open(P, O_RDWR) < 0 && errno == EACCES) << 2);
    }
    int s = 0;
    wait(&s);
    s = WEXITSTATUS(s);
    printf("another user, dmesg_restrict %d: read %s, write %s, both %s\n", on, s & 1 ? "EPERM" : "yes", s & 2 ? "EACCES" : "yes", s & 4 ? "EACCES" : "yes");
  }
  if (pwrite(d, &was, 1, 0) != 1) printf("dmesg_restrict: errno %d\n", errno);
  set("ratelimit");
  if (sum != LINUX) fprintf(stdout, "devkmsg: not what Linux says (sum %#x)\n", sum);
  return sum != LINUX;
}
