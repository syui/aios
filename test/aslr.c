// ASLR (kernel/src/aslr.rs): exec ごとに、プログラム (PIE)、brk、mmap、vDSO、スタックの番地がちがうか。Linux でも 0 failed。
//   gcc -O2 -static-pie -fPIE -o aslr aslr.c; sudo ./aslr [DIR]   (root でなければ、personality とちらばりだけ。DIR は nosuid でないところ)
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/mman.h>
#include <sys/personality.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

enum { EXE, BRK, MMAP, VDSO, STACK, STRS, KINDS };
static const char *const name[KINDS] = {"program", "brk", "mmap", "vdso", "stack", "strings"};
typedef struct { unsigned long at[KINDS], end, big, per, secure, forked; } Where;

static int failed;
static void check(const char *what, int ok) {
  printf("%s %s\n", ok ? "ok  " : "FAIL", what);
  failed += !ok;
}

extern char _end[];
// ページより大きなそろえ (ELF の p_align になる)
static char big_[1 << 16] __attribute__((aligned(1 << 16), used));
static Where here(char **argv) {
  Where w = {{0}};
  w.at[EXE] = (unsigned long)&failed;
  w.at[BRK] = (unsigned long)sbrk(0);
  w.at[MMAP] = (unsigned long)mmap(0, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  w.at[VDSO] = getauxval(AT_SYSINFO_EHDR);
  w.at[STACK] = (unsigned long)(argv - 1);
  w.at[STRS] = (unsigned long)argv[0];
  w.end = (unsigned long)_end;
  w.big = (unsigned long)big_;
  w.per = personality(0xffffffff);
  w.secure = getauxval(AT_SECURE);
  return w;
}

static int same(const Where *a, const Where *b) { return !memcmp(a->at, b->at, sizeof a->at); }

// prog を exec して、その番地を聞く。uid が 0 でなければ、その人になって。per を personality に
static int ask(const char *prog, int uid, unsigned long per, Where *w) {
  int p[2], st;
  if (pipe(p)) return -1;
  pid_t c = fork();
  if (c == 0) {
    dup2(p[1], 1);
    close(p[0]), close(p[1]);
    if (uid && (setgid(uid) || setuid(uid))) _exit(1);
    personality(per);
    execl(prog, "aslr", "--show", (char *)0);
    perror(prog);
    _exit(2);
  }
  close(p[1]);
  int n = read(p[0], w, sizeof *w);
  close(p[0]);
  waitpid(c, &st, 0);
  return n == sizeof *w && st == 0 ? 0 : -1;
}

#define RUNS 64
static Where v[RUNS];
static int runs(const char *prog, int uid, unsigned long per, int n) {
  for (int i = 0; i < n; i++)
    if (ask(prog, uid, per, &v[i])) {
      printf("     %s as %d: no answer\n", prog, uid);
      return -1;
    }
  return 0;
}
// n 回の番地でちがいの出たビットの数と、ちがう番地の数
static int bits(int k, int n) {
  unsigned long x = 0;
  for (int i = 1; i < n; i++) x |= v[i].at[k] ^ v[0].at[k];
  return __builtin_popcountl(x);
}
static int all_same(int n) {
  for (int i = 1; i < n; i++)
    if (!same(&v[i], &v[0])) return 0;
  return 1;
}
static int distinct(int k, int n) {
  int d = 0;
  for (int i = 0; i < n; i++) {
    int j = 0;
    while (j < i && v[j].at[k] != v[i].at[k]) j++;
    d += j == i;
  }
  return d;
}

#define KNOB "/proc/sys/kernel/randomize_va_space"
static int knob(const char *s) {
  int fd = open(KNOB, O_WRONLY);
  if (fd < 0) return -1;
  int r = write(fd, s, strlen(s));
  close(fd);
  return r == (int)strlen(s) ? 0 : -1;
}

static int copy(const char *from, const char *to) {
  char b[65536];
  int in = open(from, O_RDONLY), out = open(to, O_WRONLY | O_CREAT | O_TRUNC, 0755), n;
  if (in < 0 || out < 0) return -1;
  while ((n = read(in, b, sizeof b)) > 0)
    if (write(out, b, n) != n) return -1;
  close(in);
  return close(out);
}

int main(int argc, char **argv) {
  Where me = here(argv);
  if (argc > 1 && !strcmp(argv[1], "--show")) {
    // fork した子の番地は同じ
    int st;
    pid_t c = fork();
    if (c == 0) {
      Where k = me;
      k.at[VDSO] = getauxval(AT_SYSINFO_EHDR), k.at[BRK] = (unsigned long)sbrk(0), k.at[EXE] = (unsigned long)&failed;
      _exit(!same(&k, &me));
    }
    waitpid(c, &st, 0);
    me.forked = st == 0;
    return write(1, &me, sizeof me) != sizeof me;
  }
  int aios = access("/proc/ai", F_OK) == 0;
  const char *self = "/proc/self/exe", *dir = argc > 1 ? argv[1] : ".";
  char path[4096], what[160];
  if (readlink(self, path, sizeof path - 1) < 0) return 2;
  self = path;

  check("64 runs", runs(self, 0, 0, RUNS) == 0);
  for (int k = 0; k < KINDS; k++) {
    // Linux の arm64 の既定は mmap が 18 ビット。プログラムは、そのセグメントのそろえ (64 KiB など) の分だけ少ない
    snprintf(what, sizeof what, "%s: 64 runs, hardly ever the same address, at least 14 bits differ", name[k]);
    int ok = distinct(k, RUNS) >= RUNS - 3 && bits(k, RUNS) >= 14;
    check(what, ok);
    if (!ok) printf("     %d addresses, %d bits\n", distinct(k, RUNS), bits(k, RUNS));
  }
  int apart = 1, forked = 1, low = 0, page = 1, over = 1, aligned = 1;
  for (int i = 0; i < RUNS; i++) {
    const Where *w = &v[i];
    // 重ならない: プログラム < brk < mmap < スタック
    apart &= w->at[EXE] < w->at[BRK] && w->at[BRK] < w->at[MMAP] && w->at[MMAP] < w->at[STACK] && w->at[STACK] < w->at[STRS];
    forked &= w->forked;
    low |= (w->at[STACK] ^ v[0].at[STACK]) & 0xff0;
    page &= !(w->at[STACK] & 15) && !(w->at[VDSO] & 4095) && !(w->at[MMAP] & 4095);
    aligned &= w->big % sizeof big_ == 0;
    over &= w->at[BRK] - w->end < (1UL << 30) + (1UL << 20);
  }
  if (aios) {
    // Linux では、ld.so のいらない PIE は mmap のところに置かれ、brk はそこからはなされる
    check("in order: program, brk, mmap, stack", apart);
    check("brk is not more than 1 GiB after the program", over);
  }
  check("a forked child has the addresses of its parent", forked);
  check("the stack moves within a page too, by 16 bytes", low && page);
  check("the program keeps the alignment of its segments", aligned);
  // スタックから、ほかの番地が分からない
  int rel = 0;
  for (int i = 1; i < RUNS; i++) rel += v[i].at[STACK] - v[i].at[MMAP] != v[0].at[STACK] - v[0].at[MMAP];
  check("the stack does not tell where mmap is", rel == RUNS - 1);

  check("ADDR_NO_RANDOMIZE: the same addresses 8 times", runs(self, 0, ADDR_NO_RANDOMIZE, 8) == 0 && all_same(8) && v[0].per == ADDR_NO_RANDOMIZE);

  if (geteuid() == 0) {
    char old[16] = "2";
    int fd = open(KNOB, O_RDONLY), n = read(fd, old, sizeof old - 1);
    if (n > 0) old[n] = 0;
    close(fd);
    check("randomize_va_space is 2", atoi(old) == 2);
    check("randomize_va_space 0: the same addresses 8 times", !knob("0") && !runs(self, 0, 0, 8) && all_same(8));
    int near = !knob("1") && !runs(self, 0, 0, 8);
    for (int i = 0; i < 8; i++) near &= aios ? v[i].at[BRK] - v[i].end < 1 << 20 : v[i].at[BRK] == v[0].at[BRK];
    check("randomize_va_space 1: brk is not moved by itself, the rest is", near && distinct(EXE, 8) == 8 && distinct(STACK, 8) == 8);
    check("randomize_va_space: not a number is EINVAL", knob("x") < 0 && errno == EINVAL);
    knob(old);

    // 権利の上がるプログラムは、ふつうの人の ADDR_NO_RANDOMIZE を受けつがない
    char suid[4096];
    snprintf(suid, sizeof suid, "%s/aslr-suid", dir);
    const int nobody = 65534;
    check("a copy to raise rights with", copy(self, suid) == 0);
    chmod(dir, 0755);
    check("the copy without rights: the same addresses", !runs(suid, nobody, ADDR_NO_RANDOMIZE, 4) && all_same(4) && v[0].per == ADDR_NO_RANDOMIZE);
    chmod(suid, 04755);
    check("setuid root: ADDR_NO_RANDOMIZE is gone", !runs(suid, nobody, ADDR_NO_RANDOMIZE, 8) && distinct(EXE, 8) == 8 && distinct(STACK, 8) == 8 && v[0].per == 0 && v[0].secure);
    chmod(suid, 0755);
    // cap_net_raw=ep (VFS_CAP_REVISION_2)
    unsigned cap[5] = {0x02000001, 1 << 13, 0, 0, 0};
    check("file capabilities: set", !setxattr(suid, "security.capability", cap, sizeof cap, 0));
    check("file capabilities: ADDR_NO_RANDOMIZE is gone", !runs(suid, nobody, ADDR_NO_RANDOMIZE, 8) && distinct(EXE, 8) == 8 && v[0].per == 0 && v[0].secure);
    unlink(suid);
  }
  printf("aslr: %d failed\n", failed);
  return failed != 0;
}
