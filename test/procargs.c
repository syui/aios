// システムコールの引数の端: munmap の長さ、prctl(PR_SET_NAME) の短い名前、fd がいっぱいのときの CLONE_PIDFD、waitid の
// 待たない pidfd と si_uid、同じセッションへの SIGCONT、#! の行の形、mmap の場所の頼みと MAP_32BIT と mmap_min_addr
// (ELF のセグメントも)、PR_SET_MDWE と書けて実行もできる ELF、
// MADV_POPULATE_*、そろっていない排他の読み (aarch64)。root で動かすと、uid を変えるものも見る
// gcc -O2 -static -o procargs test/procargs.c (Linux でも通る)
#define _GNU_SOURCE
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef MADV_POPULATE_READ
#define MADV_POPULATE_READ 22
#define MADV_POPULATE_WRITE 23
#endif
#ifndef CLONE_PIDFD
#define CLONE_PIDFD 0x1000
#endif
#ifndef P_PIDFD
#define P_PIDFD 3
#endif

static int n, fail;

static void ok(const char *what, int good) {
  n++;
  if (!good) {
    fail++;
    printf("FAIL %s (errno %d)\n", what, errno);
  }
}

static void *anon(void *at, size_t len, int flags) {
  errno = 0;
  return mmap(at, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | flags, -1, 0);
}

static int err(long r, int e) { return r == -1 && errno == e; }

static void memory(const char *dir) {
  long pg = 4096;
  char *a = anon(0, 4 * pg, 0);
  memset(a, 1, 4 * pg);
  ok("munmap: too long", err(syscall(SYS_munmap, a, -4096UL), EINVAL) && a[0] == 1);
  ok("munmap: past the end", err(syscall(SYS_munmap, -8192UL, 4096), EINVAL));
  ok("munmap: length 0", err(syscall(SYS_munmap, a, 0), EINVAL));
  ok("munmap: nothing there", syscall(SYS_munmap, a + pg, pg) == 0 && syscall(SYS_munmap, a + pg, pg) == 0);

  // 場所の頼み
  char *b = anon(a + pg, pg, 0);
  ok("hint: free place", b == a + pg);
  char *c = anon(a + pg, pg, 0);
  ok("hint: taken", c != MAP_FAILED && c != a + pg);
  munmap(c, pg), munmap(b, pg);
  b = anon(a + pg + 123, pg, 0);
  ok("hint: rounded down", b == a + pg);
  munmap(a, 4 * pg);
  c = anon((void *)(1UL << 60), pg, 0);
  ok("hint: past the end", c != MAP_FAILED);
  munmap(c, pg);
#ifdef __x86_64__
  b = anon(0, 1 << 20, MAP_32BIT);
  ok("MAP_32BIT", b != MAP_FAILED && (uintptr_t)b + (1 << 20) <= 1UL << 31);
  c = anon(0, 1 << 20, MAP_32BIT);
  ok("MAP_32BIT again", c != MAP_FAILED && c != b && (uintptr_t)c + (1 << 20) <= 1UL << 31);
  munmap(b, 1 << 20), munmap(c, 1 << 20);
  ok("MAP_32BIT: too long", anon(0, 3UL << 30, MAP_32BIT | MAP_NORESERVE) == MAP_FAILED && errno == ENOMEM);
#endif
  int f = open("/proc/sys/vm/mmap_min_addr", O_RDONLY), st;
  char t[32] = "";
  ok("mmap_min_addr", f >= 0 && read(f, t, 31) > 0);
  close(f);
  // 番地 0 の近くは、CAP_SYS_RAWIO のない人にはだめ
  long min = atol(t);
  pid_t k = fork();
  if (!k) {
    if (!geteuid() && setresuid(1234, 1234, 1234)) _exit(1);
    if (min && (anon(0, pg, MAP_FIXED) != MAP_FAILED || errno != EPERM)) _exit(2);
    if (min > 4096 && (anon((void *)pg, pg, MAP_FIXED) != MAP_FAILED || errno != EPERM)) _exit(3);
    b = anon((void *)pg, pg, 0);
    _exit(b == MAP_FAILED || (long)b < min ? 4 : 0);
  }
  waitpid(k, &st, 0);
  ok("near address 0", st == 0);
  ok("fixed, not aligned", anon((void *)0x10000001, pg, MAP_FIXED) == MAP_FAILED && errno == EINVAL);
  ok("fixed, past the end", anon((void *)-4096L, pg, MAP_FIXED) == MAP_FAILED && errno == ENOMEM);

  // MADV_POPULATE_*
  char p[300];
  snprintf(p, sizeof p, "%s/pa.%d", dir, getpid());
  f = open(p, O_RDWR | O_CREAT | O_TRUNC, 0600);
  if (f < 0 || ftruncate(f, 2 * pg)) perror(p);
  a = mmap(0, 4 * pg, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0);
  ok("populate", madvise(a, 2 * pg, MADV_POPULATE_READ) == 0 && madvise(a, 2 * pg, MADV_POPULATE_WRITE) == 0);
  ok("populate: past the end of the file", err(madvise(a, 4 * pg, MADV_POPULATE_READ), EFAULT));
  ok("populate write: past the end of the file", err(madvise(a + 3 * pg, pg, MADV_POPULATE_WRITE), EFAULT));
  munmap(a + pg, pg);
  ok("populate: a hole", err(madvise(a, 3 * pg, MADV_POPULATE_READ), ENOMEM));
  munmap(a, 4 * pg);
  close(f), unlink(p);
  a = mmap(0, pg, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  ok("populate write: read only", err(madvise(a, pg, MADV_POPULATE_WRITE), EINVAL));
  munmap(a, pg);
}

static void name(void) {
  char got[16] = "";
  char *a = anon(0, 8192, 0);
  munmap(a + 4096, 4096);
  strcpy(a + 4096 - 4, "end");
  ok("name at the end of a page", prctl(PR_SET_NAME, a + 4096 - 4) == 0 && prctl(PR_GET_NAME, got) == 0 && !strcmp(got, "end"));
  memset(a + 4096 - 4, 'x', 4);
  ok("name without an end", err(prctl(PR_SET_NAME, a + 4096 - 4), EFAULT));
  memset(a, 'y', 40);
  ok("long name", prctl(PR_SET_NAME, a) == 0 && prctl(PR_GET_NAME, got) == 0 && !strcmp(got, "yyyyyyyyyyyyyyy"));
  munmap(a, 4096);
}

static long clone_pidfd(int *fd) { return syscall(SYS_clone, CLONE_PIDFD | SIGCHLD, 0, fd, 0, 0); }

static void pidfds(void) {
  int st, fd = -1;
  siginfo_t si;
  // fd がいっぱいなら、子を作らない
  pid_t c = fork();
  if (!c) {
    struct rlimit r = {8, 8};
    setrlimit(RLIMIT_NOFILE, &r);
    while (dup(0) >= 0) {}
    errno = 0;
    long k = clone_pidfd(&fd);
    if (!k) _exit(0);
    if (k != -1 || errno != EMFILE) _exit(1);
    errno = 0;
    _exit(wait(0) == -1 && errno == ECHILD ? 0 : 2);
  }
  waitpid(c, &st, 0);
  ok("CLONE_PIDFD without a free fd", st == 0);
  int lowest = dup(0);
  close(lowest);
  errno = 0;
  long k = clone_pidfd((int *)8);
  if (!k) _exit(0);
  ok("CLONE_PIDFD to a bad place", k == -1 && errno == EFAULT);
  ok("and no child", err(wait(0), ECHILD));
  int again = dup(0);
  ok("and no fd", again == lowest);
  close(again);

  // 待たない pidfd
  int p[2];
  if (pipe(p)) return;
  c = clone_pidfd(&fd);
  if (!c) {
    char x;
    close(p[1]);
    _exit(read(p[0], &x, 1) ? 1 : 7);
  }
  ok("pidfd is close-on-exec", fcntl(fd, F_GETFD) == FD_CLOEXEC && (fcntl(fd, F_GETFL) & O_ACCMODE) == O_RDWR);
  fcntl(fd, F_SETFL, O_NONBLOCK);
  errno = 0;
  ok("waitid: nonblocking pidfd", err(waitid(P_PIDFD, fd, &si, WEXITED), EAGAIN));
  si.si_pid = 5;
  errno = 0;
  ok("waitid: with WNOHANG", waitid(P_PIDFD, fd, &si, WEXITED | WNOHANG) == 0 && si.si_pid == 0);
  close(p[0]), close(p[1]);
  while (waitid(P_PIDFD, fd, &si, WEXITED) == -1 && errno == EAGAIN) usleep(1000);
  ok("waitid: done", si.si_pid == c && si.si_status == 7 && si.si_code == CLD_EXITED && si.si_uid == getuid());
  close(fd);
  ok("waitid: not a pidfd", err(waitid(P_PIDFD, 0, &si, WEXITED), EBADF));
  ok("waitid: negative", err(waitid(P_PIDFD, -1, &si, WEXITED), EINVAL));
  if (!geteuid()) {
    c = fork();
    if (!c) _exit(setresuid(1234, 1234, 1234));
    ok("waitid: the uid of the child", waitid(P_PID, c, &si, WEXITED | WNOWAIT) == 0 && si.si_uid == 1234);
    ok("and again", waitid(P_PID, c, &si, WEXITED) == 0 && si.si_uid == 1234 && si.si_status == 0);

    // SIGCONT は、ほかの人のプロセスでも同じセッションなら送れる
    c = fork();
    if (!c) {
      pid_t up = getppid();
      if (setresuid(1234, 1234, 1234)) _exit(1);
      if (kill(up, SIGCONT)) _exit(2);
      if (!err(kill(up, SIGWINCH), EPERM)) _exit(3);
      setsid();
      errno = 0;
      _exit(err(kill(up, SIGCONT), EPERM) ? 0 : 4);
    }
    waitpid(c, &st, 0);
    ok("SIGCONT in the session", st == 0);
  }
}

/// #! の行 s のスクリプトを動かして、出力を out に。exec できなければ -errno
static int script(const char *dir, const char *s, size_t len, char *out, size_t cap) {
  char p[300];
  snprintf(p, sizeof p, "%s/sb.%d", dir, getpid());
  int f = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0700);
  if (f < 0 || write(f, s, len) != (ssize_t)len) perror(p);
  close(f);
  int e[2], o[2], st, bad = 0;
  if (pipe2(e, O_CLOEXEC) || pipe(o)) return -1;
  pid_t c = fork();
  if (!c) {
    dup2(o[1], 1);
    close(o[0]), close(o[1]);
    char *av[] = {"e", 0};
    execv(p, av);
    int x = errno;
    _exit(write(e[1], &x, sizeof x) < 0);
  }
  close(e[1]), close(o[1]);
  if (read(e[0], &bad, sizeof bad) < 0) bad = -1;
  size_t k = 0;
  ssize_t r;
  while (k < cap - 1 && (r = read(o[0], out + k, cap - 1 - k)) > 0) k += r;
  out[k] = 0;
  char *at = strstr(out, dir);
  if (at) *at = 0; // うしろにつくスクリプトの名前は落とす
  close(e[0]), close(o[0]);
  waitpid(c, &st, 0);
  unlink(p);
  return bad ? -bad : WEXITSTATUS(st);
}

static void shebang(const char *dir) {
  char out[1024], big[600];
#define SB(s) script(dir, s, sizeof(s) - 1, out, sizeof out)
  ok("#! ordinary", SB("#!/bin/echo a b\n") == 0 && !strcmp(out, "a b "));
  ok("#! without a newline", SB("#!/bin/echo") == 0 && !strcmp(out, ""));
  ok("#! an argument without a newline", SB("#! /bin/echo hi") == 0 && !strcmp(out, "hi "));
  ok("#! spaces at the end", SB("#!  /bin/echo \t hi  \t\n") == 0 && !strcmp(out, "hi "));
  ok("#! a NUL after the name", SB("#!/bin/echo\0abc") == 0 && !strcmp(out, ""));
  ok("#! a NUL in the argument", SB("#!/bin/echo hi\0there\n") == 0 && !strcmp(out, "hi "));
  ok("#! empty line", SB("#!\n") == -ENOEXEC && SB("#!  \n") == -ENOEXEC);
  ok("#! only", SB("#!") == -EACCES);
  memset(big, 'x', sizeof big);
  memcpy(big, "#!/bin/", 7);
  ok("#! a name too long", script(dir, big, 300, out, sizeof out) == -ENOEXEC);
  memcpy(big, "#!/bin/echo ", 12);
  ok("#! an argument too long is cut", script(dir, big, 400, out, sizeof out) == 0 && strspn(out, "x") > 200 && strspn(out, "x") < 256);
}

#ifdef __aarch64__
static volatile int bus_code;
static void *volatile bus_addr;

static void on_bus(int sig, siginfo_t *si, void *c) {
  (void)sig, (void)c;
  bus_code = si->si_code, bus_addr = si->si_addr;
  _exit(bus_code == BUS_ADRALN && bus_addr ? 0 : 1);
}

/// 16 バイトの境めをまたぐ排他の読みは、SIGBUS (BUS_ADRALN)
static void exclusive(void) {
  int st;
  pid_t c = fork();
  if (!c) {
    static char buf[64] __attribute__((aligned(64)));
    struct sigaction sa = {.sa_sigaction = on_bus, .sa_flags = SA_SIGINFO};
    sigaction(SIGBUS, &sa, 0);
    unsigned long v;
    __asm__ volatile("ldxr %0, [%1]" : "=r"(v) : "r"(buf + 13) : "memory");
    _exit(2);
  }
  waitpid(c, &st, 0);
  ok("unaligned exclusive load", st == 0);
}
#endif

// 番地 va に、読み書き実行のできるセグメントを 1 つ置き、42 で終わるだけの ELF (ET_EXEC) を作って開く
static int tiny(const char *dir, unsigned long va) {
#ifdef __aarch64__
  const uint32_t code[] = {0xd2800540, 0xd2800ba8, 0xd4000001};  // mov x0, #42; mov x8, #93; svc #0
  const int em = EM_AARCH64;
#else
  const uint8_t code[] = {0xbf, 42, 0, 0, 0, 0xb8, 60, 0, 0, 0, 0x0f, 0x05};  // mov $42, %edi; mov $60, %eax; syscall
  const int em = EM_X86_64;
#endif
  struct { Elf64_Ehdr e; Elf64_Phdr p; char code[sizeof code]; } x = {
    .e = {.e_ident = "\177ELF\2\1\1", .e_type = ET_EXEC, .e_machine = em, .e_version = 1, .e_entry = va + sizeof x.e + sizeof x.p,
          .e_phoff = sizeof x.e, .e_ehsize = sizeof x.e, .e_phentsize = sizeof x.p, .e_phnum = 1},
    .p = {.p_type = PT_LOAD, .p_flags = PF_R | PF_W | PF_X, .p_vaddr = va, .p_paddr = va, .p_filesz = sizeof x, .p_memsz = sizeof x, .p_align = 4096}};
  memcpy(x.code, code, sizeof code);
  char p[300];
  snprintf(p, sizeof p, "%s/pa.elf.%d", dir, getpid());
  int f = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0755);
  if (f < 0 || write(f, &x, sizeof x) != sizeof x) perror(p);
  close(f);
  f = open(p, O_RDONLY | O_CLOEXEC);
  unlink(p);
  return f;
}
// それを、ふつうの人が動かす。終わりかた (シグナルなら 1000 + その番号)
static int run_tiny(int f, int mdwe) {
  int st;
  pid_t k = fork();
  if (!k) {
    signal(SIGSEGV, mdwe ? SIG_IGN : SIG_DFL);
    if (!geteuid() && setresuid(1234, 1234, 1234)) _exit(1);
    if (mdwe && prctl(65 /* PR_SET_MDWE */, 1, 0, 0, 0)) _exit(2);
    char *none[] = {"tiny", NULL};
    syscall(SYS_execveat, f, "", none, none + 1, AT_EMPTY_PATH);
    _exit(3);
  }
  waitpid(k, &st, 0);
  close(f);
  return WIFSIGNALED(st) ? 1000 + WTERMSIG(st) : WEXITSTATUS(st);
}
static void low_elf(const char *dir) {
  char t[32] = "";
  int f = open("/proc/sys/vm/mmap_min_addr", O_RDONLY);
  if (f >= 0 && read(f, t, 31) > 0) close(f);
  long min = atol(t);
  ok("ELF at mmap_min_addr", run_tiny(tiny(dir, min ? min : 4096), 0) == 42);
  // exec は戻らず、新しいプログラムが SIGSEGV で終わる
  if (min) ok("ELF at address 0", run_tiny(tiny(dir, 0), 0) == 1000 + SIGSEGV);
  if (min > 4096) ok("ELF just below mmap_min_addr", run_tiny(tiny(dir, min - 4096), 0) == 1000 + SIGSEGV);
  // SIGSEGV を無視していても、止められない
  ok("MDWE: ELF that is writable and executable", run_tiny(tiny(dir, 0x400000), 1) == 1000 + SIGSEGV);
}

int main(int c, char **v) {
  const char *dir = c > 1 ? v[1] : "/tmp";
  memory(dir);
  name();
  pidfds();
  shebang(dir);
  low_elf(dir);
#ifdef __aarch64__
  exclusive();
#endif
  printf("procargs: %d checks, %d failed\n", n, fail);
  return fail != 0;
}
