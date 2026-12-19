// 部屋 (namespace と seccomp) の中と外で、よく呼ぶシステムコールの速さをくらべる (カーネル: syscall::fast と statc.rs)。root でない人で
//   cc -O2 -static -o nsbench test/nsbench.c
//   ./nsbench [-j N] [-n OPS] [-k KIND] [DIR]   DIR (既定 .) の下に作って、外 (そのまま) と、部屋と同じ形 (unshare でユーザー、PID、
//     マウントの namespace、DIR を根にして pivot_root、いつも許すものだけの seccomp) で、N プロセス (既定 4) が同時に
//     OPS 回 (既定 20000) ずつ。-k なら names の KIND 番めだけ。1 回あたりの ns (同時に動く 1 プロセスから見たもの)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/filter.h>
#include <linux/futex.h>
#include <linux/seccomp.h>
#include <sched.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int jobs = 4, ops = 20000, only = -1;
// 測るものの置き場所の前 (外は DIR の絶対のパス、部屋の中は "")
static char at[320];
static const char *names[] = {"getpid", "getuid", "futex wake", "stat", "stat (missing)", "open + close", "read 4 KiB", "mmap + munmap", "create + unlink"};
enum { KINDS = sizeof names / sizeof *names };

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e9 + t.tv_nsec;
}

static void once(int kind, int me, int i) {
  static int fd = -1, word;
  static char buf[4096];
  char p[400];
  struct stat st;
  switch (kind) {
  case 0: syscall(SYS_getpid); break;
  case 1: syscall(SYS_getuid); break;
  case 2: syscall(SYS_futex, &word, FUTEX_WAKE | FUTEX_PRIVATE_FLAG, 1, 0, 0, 0); break;
  case 3: snprintf(p, sizeof p, "%s/w/d/f%d", at, i % 64); if (stat(p, &st)) perror(p), _exit(1); break;
  case 4: snprintf(p, sizeof p, "%s/w/d/no%d", at, i % 64); stat(p, &st); break;
  case 5: snprintf(p, sizeof p, "%s/w/d/f%d", at, i % 64); { int f = open(p, O_RDONLY | O_CLOEXEC); if (f < 0) perror(p), _exit(1); close(f); } break;
  case 6: if (fd < 0) snprintf(p, sizeof p, "%s/w/d/f0", at), fd = open(p, O_RDONLY); pread(fd, buf, sizeof buf, 0); break;
  case 7: munmap(mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0), 4096); break;
  case 8: snprintf(p, sizeof p, "%s/w/c%d/t", at, me); close(open(p, O_CREAT | O_WRONLY, 0644)); unlink(p); break;
  }
}

// 根が / のいまのところで測る。答えは res に
static void measure(double *res) {
  for (int kind = 0; kind < KINDS; kind++) {
    if (only >= 0 && kind != only) continue;
    int n = kind == 8 ? ops / 10 : ops;
    int go[2], done[2];
    if (pipe(go) || pipe(done)) exit(1);
    for (int me = 0; me < jobs; me++)
      if (!fork()) {
        char c;
        close(go[1]);
        for (int i = 0; i < 200; i++) once(kind, me, i);
        write(done[1], "r", 1);
        read(go[0], &c, 1);
        for (int i = 0; i < n; i++) once(kind, me, i);
        _exit(0);
      }
    char c;
    for (int me = 0; me < jobs; me++) read(done[0], &c, 1);
    double t = now();
    close(go[1]);
    for (int st; wait(&st) > 0;) if (st) printf("%s: failed\n", names[kind]);
    res[kind] = (now() - t) / n;
    close(go[0]), close(done[0]), close(done[1]);
  }
}

static void put(const char *f, const char *s) {
  int fd = open(f, O_WRONLY);
  if (fd < 0 || write(fd, s, strlen(s)) < 0) perror(f), exit(1);
  close(fd);
}

static void enter_room(const char *dir) {
  char m[64];
  int uid = getuid(), gid = getgid();
  if (unshare(CLONE_NEWUSER | CLONE_NEWNS | CLONE_NEWPID)) perror("unshare"), exit(1);
  snprintf(m, sizeof m, "0 %d 1\n", uid), put("/proc/self/uid_map", m);
  put("/proc/self/setgroups", "deny");
  snprintf(m, sizeof m, "0 %d 1\n", gid), put("/proc/self/gid_map", m);
  mount(0, "/", 0, MS_REC | MS_PRIVATE, 0);
  if (mount(dir, dir, 0, MS_BIND, 0) || chdir(dir)) perror("bind"), exit(1);
  // 部屋にはいつも、読むだけの /etc/resolv.conf がある
  if (mount("ro", "ro", 0, MS_BIND, 0) || mount(0, "ro", 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0)) perror("ro"), exit(1);
  if (syscall(SYS_pivot_root, ".", "old") || chdir("/") || umount2("/old", MNT_DETACH)) perror("pivot_root"), exit(1);
  struct sock_filter f[] = {
      BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
      BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_reboot, 0, 1),
      BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EPERM),
      BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
  };
  struct sock_fprog fp = {sizeof f / sizeof *f, f};
  if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) || prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &fp)) perror("seccomp"), exit(1);
}

int main(int argc, char **argv) {
  int o;
  while ((o = getopt(argc, argv, "j:n:k:")) > 0)
    if (o == 'j') jobs = atoi(optarg);
    else if (o == 'n') ops = atoi(optarg);
    else if (o == 'k') only = atoi(optarg);
  char base[4096], dir[320], p[400];
  if (!realpath(argv[optind] ? argv[optind] : ".", base)) return perror("dir"), 1;
  snprintf(dir, sizeof dir, "%.300s/nsbench.XXXXXX", base);
  if (!mkdtemp(dir) || chdir(dir)) return perror(dir), 1;
  mkdir("w", 0755), mkdir("w/d", 0755), mkdir("old", 0755), mkdir("ro", 0755);
  for (int i = 0; i < 64; i++) {
    snprintf(p, sizeof p, "w/d/f%d", i);
    int fd = open(p, O_CREAT | O_WRONLY, 0644);
    for (int k = 0; k < 64; k++) write(fd, dir, 64);
    close(fd);
  }
  for (int i = 0; i < jobs; i++) snprintf(p, sizeof p, "w/c%d", i), mkdir(p, 0755);
  double *r = mmap(0, 2 * KINDS * sizeof *r, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  snprintf(at, sizeof at, "%s", dir);
  measure(r);
  at[0] = 0;
  if (!fork()) {
    enter_room(dir);
    if (!fork()) {
      measure(r + KINDS);
      _exit(0);
    }
    wait(0);
    _exit(0);
  }
  wait(0);
  printf("%d processes, ns per call:  outside      room\n", jobs);
  for (int k = 0; k < KINDS; k++) if (only < 0 || k == only) printf("  %-20s %10.0f %9.0f\n", names[k], r[k], r[KINDS + k]);
  chdir("/");
  snprintf(p, sizeof p, "rm -rf %s", dir);
  return system(p) != 0;
}
