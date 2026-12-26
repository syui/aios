// cgroup v2 の memory controller の、入れものごとのスワップ (Linux の mm/memcontrol.c の swap の charge と mm/vmscan.c の
// 入れものの中の無名のページの回収) が Linux と同じか。ext4 の上のファイル (引数のディレクトリ) を mkswap の形にして
// swapon し、memory の入れものの中のプロセスが無名のページを触る:
//   swap      memory.max (8 MiB) より多く (24 MiB) 触っても OOM にならず、こえたぶんはスワップへ出る (memory.swap.current、
//             memory.stat の pswpout)。読みなおすと中身はそのままで (pswpin)、終わるとスワップも戻る
//   swapmax   memory.swap.max が 0 なら出せないので OOM で殺される。4 MiB なら 4 MiB まで出して OOM (memory.swap.events の
//             max、memory.swap.peak)
//   copy      スワップへ出たバッファからの write と、バッファへの read も、上限のまま、EFAULT にならず中身も合う
//   reclaim   memory.reclaim は無名のページもスワップへ出す。swappiness=0 なら出さない (EAGAIN)
// root で動かす (test/ldiff.sh --root memswap @home)。数はおおまかな幅で。終わりの番号は思ったものでなかった数
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/swap.h>
#include <sys/sysinfo.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *M = "/tmp/cgs";
static char swapfile[300], datafile[300];
static int bad;
static int verbose;

static const char *en(int e) {
  switch (e) {
  case 0: return "ok";
  case EPERM: return "EPERM";
  case ENOENT: return "ENOENT";
  case EAGAIN: return "EAGAIN";
  case EBUSY: return "EBUSY";
  case EINVAL: return "EINVAL";
  case ENOMEM: return "ENOMEM";
  default: {
    static char b[32];
    snprintf(b, sizeof b, "errno %d", e);
    return b;
  }
  }
}

static char *path(const char *rel) {
  static char b[4][256];
  static int k;
  k = (k + 1) % 4;
  snprintf(b[k], sizeof b[k], "%s%s%s", M, *rel ? "/" : "", rel);
  return b[k];
}

static const char *rd(const char *p) {
  static char b[4][8192];
  static int k;
  k = (k + 1) % 4;
  int fd = open(p, O_RDONLY);
  if (fd < 0) {
    snprintf(b[k], sizeof b[k], "<%s>", en(errno));
    return b[k];
  }
  ssize_t n = read(fd, b[k], sizeof b[k] - 1);
  close(fd);
  b[k][n < 0 ? 0 : n] = 0;
  return b[k];
}

static long long val(const char *rel, const char *key) {
  const char *s = rd(path(rel));
  size_t n = strlen(key);
  for (const char *l = s; *l;) {
    if (!strncmp(l, key, n) && l[n] == ' ')
      return atoll(l + n + 1);
    const char *nl = strchr(l, '\n');
    if (!nl)
      break;
    l = nl + 1;
  }
  return -1;
}

static long long num(const char *rel) { return atoll(rd(path(rel))); }

static const char *wr_at(const char *p, const char *s) {
  int fd = open(p, O_WRONLY);
  if (fd < 0)
    return en(errno);
  ssize_t n = write(fd, s, strlen(s));
  int e = errno;
  close(fd);
  return n < 0 ? en(e) : "ok";
}

static void wr(const char *rel, const char *s) {
  char w[160];
  snprintf(w, sizeof w, "write %s '%s'", rel, s);
  printf("%-44s %s\n", w, wr_at(path(rel), s));
}

static const long long MiB = 1 << 20;

static void range(const char *what, long long v, long long lo, long long hi) {
  int ok = v >= lo && v <= hi;
  printf("%-44s %s", what, v < lo ? "low" : v > hi ? "high" : "in range");
  if (verbose)
    printf(" (%lld KiB)", v / 1024);
  putchar('\n');
  if (!ok)
    bad++;
}

static void positive(const char *what, long long v) {
  printf("%-44s %s\n", what, v > 0 ? "> 0" : v == 0 ? "0" : "missing");
}

// mkswap: ページ 0 の 1024 バイト目から版 1、最後のページ、悪いページの数 0、終わりに SWAPSPACE2
static int make_swap(const char *p, int mib) {
  int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0600);
  if (fd < 0)
    return -1;
  static char page[4096];
  memset(page, 0, sizeof page);
  long pages = (long)mib * 256;
  for (long i = 0; i < pages; i++)
    if (write(fd, page, sizeof page) != sizeof page)
      return -1;
  uint32_t h[3] = {1, (uint32_t)(pages - 1), 0};
  memcpy(page + 1024, h, sizeof h);
  memcpy(page + 4096 - 10, "SWAPSPACE2", 10);
  if (pwrite(fd, page, sizeof page, 0) != sizeof page || fsync(fd) < 0)
    return -1;
  return close(fd);
}

// ---- 中の子 (命令はパイプで: 't' N で N MiB の無名のページを触る、'v' で読みなおして中身を見る、'w' でぜんぶをファイルに書き、
// 'r' でそのファイルから読みもどす、'q' で終わる) ----

struct kid {
  pid_t pid;
  int cmd, ack;
};

static void kid_loop(int cmd, int ack) {
  char *p = 0;
  size_t len = 0;
  int f = -1;
  for (;;) {
    char c;
    if (read(cmd, &c, 1) != 1)
      _exit(0);
    char a = 'k';
    if (c == 't') {
      int mib;
      if (read(cmd, &mib, sizeof mib) != sizeof mib)
        _exit(1);
      len = (size_t)mib * MiB;
      p = mmap(0, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
      if (p == MAP_FAILED)
        _exit(2);
      for (size_t i = 0; i < len; i += 4096)
        memset(p + i, (char)(i / 4096 * 7 + 1), 4096);
    } else if (c == 'v') {
      for (size_t i = 0; i < len; i += 4096)
        if (p[i] != (char)(i / 4096 * 7 + 1) || p[i + 4095] != p[i])
          a = 'b';
    } else if (c == 'w' || c == 'r') {
      if (f < 0) {
        f = open(datafile, O_RDWR | O_CREAT | O_TRUNC, 0600);
        unlink(datafile);
      }
      for (size_t i = 0; i < len && a == 'k'; i += MiB) {
        ssize_t n = c == 'w' ? pwrite(f, p + i, MiB, i) : pread(f, p + i, MiB, i);
        if (n != MiB)
          a = n < 0 && errno == EFAULT ? 'f' : 's';
      }
    } else if (c == 'q') {
      _exit(0);
    }
    if (write(ack, &a, 1) != 1)
      _exit(3);
  }
}

static struct kid spawn(void) {
  int c[2], a[2];
  if (pipe(c) < 0 || pipe(a) < 0)
    exit(1);
  fflush(stdout);
  pid_t p = fork();
  if (p == 0) {
    close(c[1]);
    close(a[0]);
    if (strcmp(wr_at(path("m/cgroup.procs"), "0"), "ok"))
      _exit(9);
    char k = 'k';
    if (write(a[1], &k, 1) != 1)
      _exit(3);
    kid_loop(c[0], a[1]);
  }
  close(c[0]);
  close(a[1]);
  struct kid k = {p, c[1], a[0]};
  char x;
  if (read(k.ack, &x, 1) != 1)
    printf("%-44s %s\n", "spawn", "the child did not start");
  return k;
}

// 答え: ok、bad (中身がちがう)、EFAULT か short (読み書きがとちゅうまで)、died (終わった)
static const char *ask(struct kid *k, char c, int mib) {
  char x;
  if (write(k->cmd, &c, 1) != 1)
    return "died";
  if (c == 't' && write(k->cmd, &mib, sizeof mib) != sizeof mib)
    return "died";
  if (read(k->ack, &x, 1) != 1)
    return "died";
  return x == 'k' ? "ok" : x == 'f' ? "EFAULT" : x == 's' ? "short" : "bad";
}

static void read_back(struct kid *k) {
  const char *r = ask(k, 'v', 0);
  bad += strcmp(r, "ok") != 0;
  printf("%-44s %s\n", "read it back", r);
}

static void finish(struct kid *k) {
  close(k->cmd);
  close(k->ack);
  int st = 0;
  waitpid(k->pid, &st, 0);
  printf("%-44s %s\n", "child",
         WIFEXITED(st) ? (WEXITSTATUS(st) == 0 ? "exit 0" : "exit !0") : WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL ? "SIGKILL" : "died");
}

// スワップと memory.current が落ちつくまで (子が終わったあとの片づけ)
static void settle(void) {
  for (int i = 0; i < 100 && (num("m/memory.swap.current") > 0 || num("m/memory.current") > MiB); i++)
    usleep(20000);
}

// ディスクから読んだフォルトの数 (/proc/PID/stat の majflt)
static long long majflt(pid_t pid) {
  char p[64];
  snprintf(p, sizeof p, "/proc/%d/stat", pid);
  const char *s = strrchr(rd(p), ')');
  long long n = -1;
  if (s) sscanf(s + 2, "%*c %*d %*d %*d %*d %*d %*u %*u %*u %lld", &n);
  return n;
}

static void sec_swap(void) {
  puts("== swap");
  wr("m/memory.max", "8M");
  long long o0 = val("m/memory.stat", "pswpout"), i0 = val("m/memory.stat", "pswpin"), e0 = val("m/memory.events", "max");
  struct kid k = spawn();
  printf("%-44s %s\n", "touch 24 MiB", ask(&k, 't', 24));
  range("memory.current", num("m/memory.current"), 0, 8 * MiB);
  range("memory.swap.current", num("m/memory.swap.current"), 15 * MiB, 25 * MiB);
  range("memory.stat anon", val("m/memory.stat", "anon"), 0, 8 * MiB);
  positive("memory.stat pswpout", val("m/memory.stat", "pswpout") - o0);
  positive("memory.events max", val("m/memory.events", "max") - e0);
  printf("%-44s %lld\n", "memory.events oom_kill", val("m/memory.events", "oom_kill"));
  long long m0 = majflt(k.pid), g0 = val("m/memory.stat", "pgmajfault");
  read_back(&k);
  positive("memory.stat pswpin", val("m/memory.stat", "pswpin") - i0);
  positive("memory.stat pgmajfault", val("m/memory.stat", "pgmajfault") - g0);
  positive("majflt of the child", majflt(k.pid) - m0);
  range("memory.current (read back)", num("m/memory.current"), 0, 8 * MiB);
  finish(&k);
  settle();
  range("memory.swap.current (child gone)", num("m/memory.swap.current"), 0, 0);
  range("memory.current (child gone)", num("m/memory.current"), 0, MiB);
}

// 24 MiB のバッファのうち 8 MiB しかメモリにないまま、ファイルへ書き、読みもどす。書いたページも同じ入れものの上限に入る
static void sec_copy(void) {
  puts("== copy");
  wr("m/memory.max", "8M");
  struct kid k = spawn();
  printf("%-44s %s\n", "touch 24 MiB", ask(&k, 't', 24));
  for (int i = 0; i < 3; i++) {
    const char *w = ask(&k, 'w', 0), *g = ask(&k, 'r', 0);
    bad += strcmp(w, "ok") != 0 || strcmp(g, "ok") != 0;
    printf("%-44s %s, %s\n", "write 24 MiB from it, read 24 MiB into it", w, g);
    read_back(&k);
  }
  finish(&k);
  settle();
}

static void sec_swapmax(void) {
  puts("== swapmax");
  wr("m/memory.swap.max", "0");
  long long k0 = val("m/memory.events", "oom_kill");
  struct kid k = spawn();
  printf("%-44s %s\n", "touch 24 MiB (swap.max 0)", ask(&k, 't', 24));
  finish(&k);
  printf("%-44s %lld\n", "memory.events oom_kill", val("m/memory.events", "oom_kill") - k0);
  settle();
  wr("m/memory.swap.max", "4M");
  // memory.swap.peak は書いた口だけ数えなおす (Linux の peak_write)
  int pk = open(path("m/memory.swap.peak"), O_RDWR);
  printf("%-44s %s\n", "write m/memory.swap.peak 'reset'", pk < 0 ? en(errno) : write(pk, "reset", 5) < 0 ? en(errno) : "ok");
  long long s0 = val("m/memory.swap.events", "max");
  k = spawn();
  printf("%-44s %s\n", "touch 24 MiB (swap.max 4M)", ask(&k, 't', 24));
  finish(&k);
  printf("%-44s %lld\n", "memory.events oom_kill", val("m/memory.events", "oom_kill") - k0);
  positive("memory.swap.events max", val("m/memory.swap.events", "max") - s0);
  char b[64] = {0};
  if (pk < 0 || pread(pk, b, sizeof b - 1, 0) < 0)
    b[0] = 0;
  close(pk);
  range("memory.swap.peak (the reset fd)", atoll(b), 3 * MiB, 4 * MiB);
  settle();
  wr("m/memory.swap.max", "max");
}

static void sec_reclaim(void) {
  puts("== reclaim");
  wr("m/memory.max", "max");
  struct kid k = spawn();
  printf("%-44s %s\n", "touch 8 MiB", ask(&k, 't', 8));
  range("memory.stat anon", val("m/memory.stat", "anon"), 8 * MiB, 9 * MiB);
  wr("m/memory.reclaim", "4M swappiness=0");
  range("memory.swap.current (swappiness=0)", num("m/memory.swap.current"), 0, 0);
  wr("m/memory.reclaim", "4M");
  range("memory.stat anon (after reclaim)", val("m/memory.stat", "anon"), 3 * MiB, 5 * MiB);
  range("memory.swap.current", num("m/memory.swap.current"), 3 * MiB, 5 * MiB);
  read_back(&k);
  finish(&k);
  settle();
  range("memory.swap.current (child gone)", num("m/memory.swap.current"), 0, 0);
}

// sysinfo(2) のスワップの数が /proc/meminfo と同じか
static void sec_sysinfo(void) {
  struct sysinfo s;
  sysinfo(&s);
  unsigned long total = 0, spare = 0;
  FILE *f = fopen("/proc/meminfo", "r");
  char line[200];
  while (f && fgets(line, sizeof line, f)) {
    sscanf(line, "SwapTotal: %lu", &total);
    sscanf(line, "SwapFree: %lu", &spare);
  }
  if (f) fclose(f);
  bad += s.totalswap / 1024 * s.mem_unit != total || s.freeswap / 1024 * s.mem_unit != spare;
  printf("%-44s %s\n", "sysinfo totalswap", s.totalswap / 1024 * s.mem_unit == total ? "ok" : "not SwapTotal");
  printf("%-44s %s\n", "sysinfo freeswap", s.freeswap / 1024 * s.mem_unit == spare ? "ok" : "not SwapFree");
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  if (geteuid() != 0) {
    printf("memswap: needs root\n");
    return 1;
  }
  const char *dir = argc > 1 ? argv[1] : "/tmp";
  // 2 つめの引数 -v: 幅で見る数も出す (しらべるとき)
  verbose = argc > 2 && strcmp(argv[2], "-v") == 0;
  snprintf(swapfile, sizeof swapfile, "%s/.memswap", dir);
  snprintf(datafile, sizeof datafile, "%s/.memswap-data", dir);
  if (make_swap(swapfile, 64) < 0) {
    printf("mkswap: %s\n", en(errno));
    return 1;
  }
  printf("%-44s %s\n", "swapon (64 MiB file)", swapon(swapfile, 0) < 0 ? en(errno) : "ok");
  sec_sysinfo();
  mkdir(M, 0755);
  if (mount("cgroup2", M, "cgroup2", 0, NULL) < 0) {
    printf("mount cgroup2: %s\n", en(errno));
    return 1;
  }
  wr("cgroup.subtree_control", "+memory");
  printf("%-44s %s\n", "mkdir m", mkdir(path("m"), 0755) < 0 ? en(errno) : "ok");
  sec_swap();
  sec_copy();
  sec_swapmax();
  sec_reclaim();
  usleep(100000);
  printf("%-44s %s\n", "rmdir m", rmdir(path("m")) < 0 ? en(errno) : "ok");
  // 根の +memory を戻す (同じ VM で次に動くテストのために。出さない)
  wr_at(path("cgroup.subtree_control"), "-memory");
  umount(M);
  rmdir(M);
  printf("%-44s %s\n", "swapoff", swapoff(swapfile) < 0 ? en(errno) : "ok");
  unlink(swapfile);
  printf("memswap: %d bad\n", bad);
  return bad;
}
