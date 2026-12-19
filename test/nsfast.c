// 大きなロックなしの道 (カーネル: syscall::fast、statc.rs、fastdir.rs) が、namespace と seccomp の中で、まちがった答えを
// 出さないか。どれも何度か呼んで、覚えのある (速い) ほうの答えも見る。root でない人 (ai) で、ext4 の DIR (既定 .) で:
//   zig cc -target aarch64-linux-musl -O2 -static -o nsfast test/nsfast.c && ./nsfast [DIR]
// 見るもの: 中の番号 (uid、pid)、同じパスがマウントの namespace ごとにちがうもの、読むだけのマウント (EROFS: bind、根、あとから
// 読むだけにしたとき、書いている最中)、noexec、ファイルの bind、statx のマウントの番号、たくさんのマウント先、持ち主の
// 写っていないもの、外のファイルシステムをまるごと読むだけにはできないこと、seccomp (番号で断る、引数で断る、重ねる、TSYNC、x86_64 の古い番号)
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { WARM = 4 };
static int fails;
static char base[300];
static uid_t uid;
static gid_t gid;

// 子の中で true でなければ、わけを言って終わる
#define NEED(cond) ((cond) ? (void)0 : bad(__LINE__, #cond))
static void bad(int line, const char *what) {
  printf("  line %d: %s (errno %d %s)\n", line, what, errno, strerror(errno));
  fflush(stdout);
  _exit(1);
}

static void test(const char *name, void (*fn)(void)) {
  char d[400];
  snprintf(d, sizeof d, "%s/t", base);
  mkdir(d, 0755);
  pid_t p = fork();
  if (!p) {
    if (chdir(d)) _exit(1);
    fn();
    fflush(stdout);
    _exit(0);
  }
  int st;
  waitpid(p, &st, 0);
  if (st) printf("FAIL %s (status %x)\n", name, st), fails++;
  else printf("ok %s\n", name);
  fflush(stdout);
  snprintf(d, sizeof d, "chmod -R u+rwx '%s/t' 2>/dev/null; rm -rf '%s/t'", base, base);
  if (system(d)) printf("  rm failed\n");
}

static void put(const char *f, const char *s) {
  int fd = open(f, O_WRONLY | O_CREAT, 0644);
  NEED(fd >= 0);
  NEED(write(fd, s, strlen(s)) == (ssize_t)strlen(s));
  close(fd);
}

// ユーザー (自分を 0 に) とマウントの namespace に入る。flags はほかの CLONE_NEW*
static void enter(int flags) {
  char m[64];
  NEED(!unshare(CLONE_NEWUSER | CLONE_NEWNS | flags));
  snprintf(m, sizeof m, "0 %d 1\n", uid), put("/proc/self/uid_map", m);
  put("/proc/self/setgroups", "deny");
  snprintf(m, sizeof m, "0 %d 1\n", gid), put("/proc/self/gid_map", m);
  NEED(!mount(0, "/", 0, MS_REC | MS_PRIVATE, 0));
}

// 何度か stat して、いつも同じ inode か (なければ 0)
static ino_t ino_of(const char *p) {
  struct stat st;
  ino_t i = 0;
  for (int k = 0; k < WARM; k++) {
    ino_t n = stat(p, &st) ? 0 : st.st_ino;
    if (!n) NEED(errno == ENOENT);
    if (k) NEED(n == i);
    i = n;
  }
  return i;
}

// 何度か作って消す。できれば 0、できなければ errno (いつも同じこと)
static int try_create(const char *p) {
  int e = 0;
  for (int k = 0; k < WARM; k++) {
    int fd = open(p, O_CREAT | O_WRONLY, 0644), n = fd < 0 ? errno : 0;
    if (fd >= 0) close(fd), NEED(!unlink(p));
    if (k) NEED(n == e);
    e = n;
  }
  return e;
}

static int try_open(const char *p, int flags) {
  int e = 0;
  for (int k = 0; k < WARM; k++) {
    int fd = open(p, flags), n = fd < 0 ? errno : 0;
    if (fd >= 0) close(fd);
    if (k) NEED(n == e);
    e = n;
  }
  return e;
}

static int try_unlink(const char *p) {
  for (int k = 0; k < WARM; k++) if (!unlink(p)) return 0;
  return errno;
}

static void wait_ok(pid_t p) {
  int st;
  NEED(waitpid(p, &st, 0) == p);
  NEED(st == 0);
}

static void *tid_thread(void *a) {
  long *r = a;
  for (int k = 0; k < WARM; k++) r[0] = syscall(SYS_getpid), r[1] = syscall(SYS_gettid);
  return 0;
}

static void ids(void) {
  put("f", "x");
  struct stat st;
  for (int k = 0; k < WARM; k++) NEED(!stat("f", &st) && st.st_uid == uid && st.st_gid == gid);
  enter(CLONE_NEWPID);
  pid_t p = fork();
  if (!p) {
    for (int k = 0; k < WARM; k++) {
      NEED(syscall(SYS_getpid) == 1 && syscall(SYS_gettid) == 1 && syscall(SYS_getppid) == 0);
      NEED(getuid() == 0 && geteuid() == 0 && getgid() == 0 && getegid() == 0);
      NEED(!stat("f", &st) && st.st_uid == 0 && st.st_gid == 0);
      NEED(!stat("/etc/passwd", &st) && st.st_uid == 65534 && st.st_gid == 65534);
      struct statx sx;
      NEED(!statx(AT_FDCWD, "f", 0, STATX_BASIC_STATS, &sx) && sx.stx_uid == 0 && sx.stx_gid == 0);
    }
    pid_t c = fork();
    if (!c) {
      NEED(syscall(SYS_getpid) == 2 && syscall(SYS_getppid) == 1 && syscall(SYS_getpgid, 0) == 0);
      _exit(0);
    }
    NEED(c == 2);
    wait_ok(c);
    long r[2];
    pthread_t t;
    NEED(!pthread_create(&t, 0, tid_thread, r) && !pthread_join(t, 0));
    NEED(r[0] == 1 && r[1] == 3);
    _exit(0);
  }
  NEED(p > 0);
  wait_ok(p);
}

// 同じパスが、namespace ごとにちがうもの: 中は d に e をかぶせ、外はそのまま。両方で同時に引きつづける
static void isolation(void) {
  NEED(!mkdir("d", 0755) && !mkdir("e", 0755));
  put("d/f", "dd"), put("e/f", "eeee"), put("d/only-d", ""), put("e/only-e", "");
  ino_t d = ino_of("d"), e = ino_of("e"), df = ino_of("d/f"), ef = ino_of("e/f");
  NEED(d && e && df && ef && d != e && df != ef);
  int go[2], up[2];
  NEED(!pipe(go) && !pipe(up));
  pid_t p = fork();
  char c;
  if (!p) {
    enter(0);
    NEED(ino_of("d") == d && ino_of("d/only-d"));
    NEED(!mount("e", "d", 0, MS_BIND, 0));
    NEED(ino_of("d") == e && ino_of("d/f") == ef && ino_of("d/only-e") && !ino_of("d/only-d"));
    write(up[1], "u", 1);
    close(go[1]);
    read(go[0], &c, 1);
    char b[8];
    for (int i = 0; i < 20000; i++) {
      struct stat st;
      NEED(!stat("d/f", &st) && st.st_ino == ef && st.st_size == 4);
      NEED(stat("d/only-d", &st) && errno == ENOENT);
      int fd = open("d/f", O_RDONLY);
      NEED(fd >= 0 && read(fd, b, 8) == 4 && b[0] == 'e');
      close(fd);
      if (i % 100 == 0) {
        NEED(!umount2("d", MNT_DETACH));
        NEED(!stat("d/f", &st) && st.st_ino == df && !stat("d/only-d", &st));
        NEED(!mount("e", "d", 0, MS_BIND, 0));
      }
    }
    _exit(0);
  }
  read(up[0], &c, 1);
  NEED(ino_of("d") == d && ino_of("d/f") == df && !ino_of("d/only-e") && ino_of("d/only-d"));
  close(go[0]), close(go[1]);
  char b[8];
  for (int i = 0; i < 20000; i++) {
    struct stat st;
    NEED(!stat("d/f", &st) && st.st_ino == df && st.st_size == 2);
    NEED(stat("d/only-e", &st) && errno == ENOENT);
    int fd = open("d/f", O_RDONLY);
    NEED(fd >= 0 && read(fd, b, 8) == 2 && b[0] == 'd');
    close(fd);
    // 中では e に見える名前も、外の d に作る
    if (i % 50 == 0) NEED(!try_create("d/new"));
  }
  wait_ok(p);
}

// 読むだけの bind: 同じディレクトリが、外と、中のほかの道からは書ける
static void read_only(void) {
  NEED(!mkdir("d", 0755) && !mkdir("ro", 0755) && !mkdir("d/s", 0755));
  put("d/f", "x"), put("d/s/f", "x");
  NEED(!try_create("d/new") && !try_create("d/s/new") && !try_open("d/f", O_WRONLY));
  int up[2], go[2];
  NEED(!pipe(up) && !pipe(go));
  pid_t p = fork();
  char c;
  if (!p) {
    enter(0);
    NEED(!mount("d", "ro", 0, MS_BIND, 0));
    NEED(!try_create("ro/new") && !try_create("ro/s/new") && !try_open("ro/f", O_WRONLY) && !try_open("ro/s/f", O_RDWR));
    for (int round = 0; round < 3; round++) {
      NEED(!mount(0, "ro", 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0));
      NEED(try_create("ro/new") == EROFS && try_create("ro/s/new") == EROFS);
      NEED(try_open("ro/f", O_WRONLY) == EROFS && try_open("ro/s/f", O_RDWR) == EROFS && !try_open("ro/f", O_RDONLY));
      NEED(try_unlink("ro/f") == EROFS && try_unlink("ro/s/f") == EROFS);
      NEED(!try_create("d/new") && !try_create("d/s/new") && !try_open("d/f", O_WRONLY));
      if (round == 0) write(up[1], "u", 1), close(go[1]), read(go[0], &c, 1);
      NEED(!mount(0, "ro", 0, MS_REMOUNT | MS_BIND, 0));
      NEED(!try_create("ro/new") && !try_create("ro/s/new") && !try_open("ro/f", O_WRONLY));
    }
    // mount_setattr と、読むだけの根 (pivot_root)
    NEED(!mount(0, "ro", 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0));
    NEED(!chdir("ro") && !syscall(SYS_pivot_root, ".", "s"));
    NEED(!chdir("/") && try_create("/new") == EROFS && try_open("/f", O_WRONLY) == EROFS && !try_open("/f", O_RDONLY) && try_unlink("/f") == EROFS);
    _exit(0);
  }
  read(up[0], &c, 1);
  NEED(!try_create("d/new") && !try_create("d/s/new") && !try_open("d/f", O_WRONLY));
  close(go[0]), close(go[1]);
  wait_ok(p);
}

// 書いている最中に読むだけにする: mount が戻ったあとは、だれも書けていない
static int entries(const char *d) {
  DIR *o = opendir(d);
  int n = 0;
  NEED(o);
  while (readdir(o)) n++;
  closedir(o);
  return n;
}

static void ro_race(void) {
  enter(0);
  NEED(!mkdir("d", 0755) && !mount("d", "d", 0, MS_BIND, 0) && !chdir("."));
  volatile int *stop = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  pid_t kid[3];
  for (int k = 0; k < 3; k++)
    if (!(kid[k] = fork())) {
      char p[64];
      long made = 0;
      for (int i = 0; !*stop; i++) {
        snprintf(p, sizeof p, "d/%d-%d", k, i);
        int fd = open(p, O_CREAT | O_EXCL | O_WRONLY, 0644);
        if (fd < 0) NEED(errno == EROFS), i--;
        else close(fd), made++;
        if (i % 8 == 7 && unlink(p)) NEED(errno == EROFS || errno == ENOENT);
      }
      NEED(made > 0);
      _exit(0);
    }
  for (int r = 0; r < 60; r++) {
    usleep(1500);
    NEED(!mount(0, "d", 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0));
    int n = entries("d");
    struct stat a, b;
    NEED(!stat("d", &a));
    usleep(1500);
    NEED(entries("d") == n && !stat("d", &b) && a.st_mtim.tv_nsec == b.st_mtim.tv_nsec && a.st_mtim.tv_sec == b.st_mtim.tv_sec);
    NEED(!mount(0, "d", 0, MS_REMOUNT | MS_BIND, 0));
  }
  *stop = 1;
  for (int k = 0; k < 3; k++) wait_ok(kid[k]);
}

static int exec_map(const char *p) {
  int e = 0;
  for (int k = 0; k < WARM; k++) {
    int fd = open(p, O_RDONLY);
    char b;
    NEED(fd >= 0 && read(fd, &b, 1) == 1);
    void *m = mmap(0, 4096, PROT_READ | PROT_EXEC, MAP_PRIVATE, fd, 0);
    e = m == MAP_FAILED ? errno : 0;
    if (!e) munmap(m, 4096);
    close(fd);
  }
  return e;
}

static void noexec(void) {
  NEED(!mkdir("d", 0755));
  put("d/x", "#!/bin/sh\n");
  NEED(!chmod("d/x", 0755) && !exec_map("d/x"));
  enter(0);
  NEED(!mount("d", "d", 0, MS_BIND, 0) && !exec_map("d/x"));
  NEED(!mount(0, "d", 0, MS_REMOUNT | MS_BIND | MS_NOEXEC, 0));
  NEED(exec_map("d/x") == EPERM && !try_create("d/new"));
  NEED(!mount(0, "d", 0, MS_REMOUNT | MS_BIND, 0) && !exec_map("d/x"));
}

static void file_bind(void) {
  put("a", "aa"), put("b", "bbbb");
  ino_t a = ino_of("a"), b = ino_of("b");
  enter(0);
  NEED(ino_of("a") == a);
  NEED(!mount("b", "a", 0, MS_BIND, 0) && ino_of("a") == b && !try_open("a", O_WRONLY));
  NEED(!mount(0, "a", 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0) && try_open("a", O_WRONLY) == EROFS && !try_open("b", O_WRONLY) && !try_open("a", O_RDONLY));
  NEED(!umount2("a", MNT_DETACH) && ino_of("a") == a && !try_open("a", O_WRONLY));
  // 自分の上に自分を読むだけで
  NEED(!mount("a", "a", 0, MS_BIND, 0) && !mount(0, "a", 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0));
  NEED(ino_of("a") == a && try_open("a", O_WRONLY) == EROFS);
}

// statx の stx_mnt_id (musl の struct statx にはない) と STATX_ATTR_MOUNT_ROOT
static unsigned long mnt_id(const char *p, int *root) {
  union { struct statx sx; unsigned long w[32]; unsigned mask; } u;
  unsigned long id = 0;
  for (int k = 0; k < WARM; k++) {
    NEED(!syscall(SYS_statx, AT_FDCWD, p, 0, STATX_BASIC_STATS | 0x1000, &u) && u.mask & 0x1000);
    if (k) NEED(u.w[18] == id);
    id = u.w[18];
    *root = !!(u.w[1] & 0x2000);
  }
  return id;
}

static void mount_ids(void) {
  NEED(!mkdir("d", 0755) && !mkdir("m", 0755) && !mkdir("d/s", 0755));
  put("d/f", "x"), put("d/s/g", "x");
  int r;
  unsigned long out = mnt_id("d/f", &r);
  NEED(!r && mnt_id("d", &r) == out && !r);
  enter(0);
  unsigned long here = mnt_id("d/f", &r);
  NEED(!r && here != out);
  NEED(!mount("d", "m", 0, MS_BIND, 0));
  unsigned long m = mnt_id("m", &r);
  NEED(r && m != here);
  NEED(mnt_id("m/f", &r) == m && !r && mnt_id("m/s/g", &r) == m && !r && mnt_id("m/s", &r) == m && !r);
  NEED(mnt_id("d/f", &r) == here && !r && mnt_id("d", &r) == here && !r);
}

// 大きなロックなしに引く名前がマウント先なら、かぶせたもの (表に入りきらない数でも)
static void many_mounts(void) {
  enum { N = 80 };
  char p[64], q[64];
  NEED(!mkdir("src", 0755) && !mkdir("p", 0755));
  put("src/in", "");
  ino_t own[N], src = ino_of("src");
  for (int i = 0; i < N; i++) snprintf(p, sizeof p, "p/m%d", i), NEED(!mkdir(p, 0755)), own[i] = ino_of(p);
  enter(0);
  for (int n = 10; n <= N; n += 35) {
    for (int i = 0; i < n; i++) snprintf(p, sizeof p, "p/m%d", i), NEED(!mount("src", p, 0, MS_BIND, 0));
    ino_of("p");
    for (int i = 0; i < N; i++) {
      snprintf(p, sizeof p, "p/m%d", i), snprintf(q, sizeof q, "p/m%d/in", i);
      NEED(ino_of(p) == (i < n ? src : own[i]));
      NEED(!!ino_of(q) == (i < n));
    }
    // 前のほうから外す (うしろのものがずれる)
    for (int i = 0; i < n; i++) {
      struct stat st;
      snprintf(p, sizeof p, "p/m%d", i), NEED(!umount2(p, MNT_DETACH));
      NEED(!stat(p, &st) && st.st_ino == own[i]);
      snprintf(p, sizeof p, "p/m%d", n - 1);
      if (i < n - 1) NEED(!stat(p, &st) && st.st_ino == src);
    }
  }
}

// 中の root は、外のファイルシステムをまるごと読むだけにはできない (できると、外のみなが書けなくなる)。マウントだけと、
// 自分で作った tmpfs はできる
static void superblock(void) {
  NEED(!mkdir("d", 0755) && !mkdir("t", 0755));
  pid_t p = fork();
  if (!p) {
    enter(0);
    NEED(!mount("d", "d", 0, MS_BIND, 0));
    NEED(mount(0, "d", 0, MS_REMOUNT | MS_RDONLY, 0) == -1 && errno == EPERM && !try_create("d/a"));
    NEED(!mount(0, "d", 0, MS_REMOUNT | MS_BIND | MS_RDONLY, 0) && try_create("d/a") == EROFS);
    NEED(!mount("t", "t", "tmpfs", 0, 0) && !try_create("t/a"));
    NEED(!mount(0, "t", 0, MS_REMOUNT | MS_RDONLY, 0) && try_create("t/a") == EROFS);
    _exit(0);
  }
  wait_ok(p);
  NEED(!try_create("d/a") && !try_create("a"));
}

// 中の root でも、持ち主の写っていないものには手が出ない。自分のもの (mode 0) は開ける。外の自分は開けない
static void owners(void) {
  struct stat st;
  put("mine", "x");
  NEED(!chmod("mine", 0));
  if (uid) NEED(try_open("mine", O_RDONLY) == EACCES);
  // x86-vm.py の小さな根には /etc/shadow がない
  int shadow = !stat("/etc/shadow", &st);
  if (uid) NEED((!shadow || try_open("/etc/shadow", O_RDONLY) == EACCES) && try_create("/etc/nsfast") == EACCES);
  int up[2];
  NEED(!pipe(up));
  pid_t p = fork();
  if (!p) {
    enter(0);
    NEED(!try_open("mine", O_RDONLY) && !try_open("mine", O_RDWR));
    if (uid) NEED((!shadow || try_open("/etc/shadow", O_RDONLY) == EACCES) && try_create("/etc/nsfast") == EACCES && try_unlink("/etc/passwd") == EACCES);
    NEED(!try_create("new"));
    put("made", "");
    write(up[1], "u", 1);
    _exit(0);
  }
  wait_ok(p);
  if (uid) NEED(try_open("mine", O_RDONLY) == EACCES);
  NEED(!stat("made", &st) && st.st_uid == uid && st.st_gid == gid);
}

#if defined(__x86_64__)
#define ARCH AUDIT_ARCH_X86_64
#else
#define ARCH AUDIT_ARCH_AARCH64
#endif
#define NR(n, yes, no) BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)), BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, n, yes, no)
#define RET(v) BPF_STMT(BPF_RET | BPF_K, v)

static long filter(struct sock_filter *f, int n, int flags) {
  struct sock_fprog p = {n, f};
  NEED(!prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0));
  return syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER, flags, &p);
}
#define FILTER(flags, ...) do { struct sock_filter f[] = {__VA_ARGS__}; NEED(!filter(f, sizeof f / sizeof *f, flags)); } while (0)
#define DENY(n, e) NR(n, 0, 1), RET(SECCOMP_RET_ERRNO | (e)), RET(SECCOMP_RET_ALLOW)

static void seccomp_nr(void) {
  struct stat st;
  put("f", "x");
  NEED(!try_open("f", O_RDONLY) && ino_of("f"));
  // arch も見るフィルタ (よくある形)
  FILTER(0, BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, arch)), BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, ARCH, 1, 0), RET(SECCOMP_RET_KILL_PROCESS), DENY(SYS_getuid, 77));
  for (int k = 0; k < WARM; k++) {
    errno = 0;
    NEED(syscall(SYS_getuid) == -1 && errno == 77);
    NEED(syscall(SYS_geteuid) == (long)uid && syscall(SYS_getpid) > 0 && !stat("f", &st));
  }
  // 重ねる: 前のものが断るものは、あとのものが許しても断る
  FILTER(0, DENY(SYS_geteuid, 78));
  for (int k = 0; k < WARM; k++) NEED(syscall(SYS_getuid) == -1 && errno == 77 && syscall(SYS_geteuid) == -1 && errno == 78 && syscall(SYS_getgid) == (long)gid);
  // 子にも
  pid_t p = fork();
  if (!p) {
    for (int k = 0; k < WARM; k++) NEED(syscall(SYS_getuid) == -1 && errno == 77 && syscall(SYS_geteuid) == -1 && errno == 78 && !stat("f", &st));
    _exit(0);
  }
  wait_ok(p);
  FILTER(0, DENY(SYS_openat, EPERM));
  for (int k = 0; k < WARM; k++) NEED(syscall(SYS_openat, AT_FDCWD, "f", O_RDONLY, 0) == -1 && errno == EPERM);
  NEED(!stat("f", &st));
#if defined(__x86_64__)
  // 古い番号は、新しい番号とべつに見る
  for (int k = 0; k < WARM; k++) {
    int fd = syscall(SYS_open, "f", O_RDONLY, 0);
    NEED(fd >= 0 && !close(fd));
  }
  FILTER(0, DENY(SYS_open, 79));
  for (int k = 0; k < WARM; k++) NEED(syscall(SYS_open, "f", O_RDONLY, 0) == -1 && errno == 79);
#endif
}

static void seccomp_args(void) {
  put("f", "x");
  NEED(!try_create("new") && !try_open("f", O_RDONLY));
  // O_CREAT のある openat だけ EPERM
  FILTER(0, NR(SYS_openat, 0, 3), BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args[2])), BPF_JUMP(BPF_JMP | BPF_JSET | BPF_K, O_CREAT, 0, 1),
         RET(SECCOMP_RET_ERRNO | 80), RET(SECCOMP_RET_ALLOW));
  for (int k = 0; k < WARM; k++) {
    NEED(syscall(SYS_openat, AT_FDCWD, "new", O_CREAT | O_WRONLY, 0644) == -1 && errno == 80);
    int fd = syscall(SYS_openat, AT_FDCWD, "f", O_RDONLY, 0);
    NEED(fd >= 0 && !close(fd));
  }
}

static volatile int denied, quit;
static void *uid_loop(void *a) {
  (void)a;
  // フィルタのかかった (denied) あとに呼んだものが、許されてはいけない
  while (!quit) {
    int after = __atomic_load_n(&denied, __ATOMIC_SEQ_CST);
    long r = syscall(SYS_getuid);
    if (after && r != -1) return (void *)1;
  }
  return 0;
}

static void seccomp_tsync(void) {
  pthread_t t[3];
  for (int i = 0; i < 3; i++) NEED(!pthread_create(&t[i], 0, uid_loop, 0));
  usleep(20000);
  FILTER(SECCOMP_FILTER_FLAG_TSYNC, DENY(SYS_getuid, 81));
  __atomic_store_n(&denied, 1, __ATOMIC_SEQ_CST);
  usleep(20000);
  quit = 1;
  for (int i = 0; i < 3; i++) {
    void *r;
    NEED(!pthread_join(t[i], &r) && !r);
  }
}

static void seccomp_kill(void) {
  for (int strict = 0; strict < 2; strict++) {
    pid_t p = fork();
    if (!p) {
      if (strict) prctl(PR_SET_SECCOMP, SECCOMP_MODE_STRICT, 0, 0, 0);
      else FILTER(0, NR(SYS_getuid, 0, 1), RET(SECCOMP_RET_KILL_PROCESS), RET(SECCOMP_RET_ALLOW));
      syscall(SYS_getuid);
      syscall(SYS_exit, 0);
    }
    int st;
    NEED(waitpid(p, &st, 0) == p && WIFSIGNALED(st) && WTERMSIG(st) == (strict ? SIGKILL : SIGSYS));
  }
}

int main(int argc, char **argv) {
  char d[PATH_MAX];
  if (!realpath(argc > 1 ? argv[1] : ".", d)) return perror("dir"), 1;
  snprintf(base, sizeof base, "%.280s/nsfast.XXXXXX", d);
  if (!mkdtemp(base)) return perror(base), 1;
  uid = getuid(), gid = getgid();
  test("ids in user and pid namespaces", ids);
  test("same path in two mount namespaces", isolation);
  test("read-only bind", read_only);
  test("read-only while writing", ro_race);
  test("noexec", noexec);
  test("file bind", file_bind);
  test("statx mount id", mount_ids);
  test("many mount points", many_mounts);
  test("unmapped owners", owners);
  test("file system of others", superblock);
  test("seccomp by number", seccomp_nr);
  test("seccomp by argument", seccomp_args);
  test("seccomp TSYNC", seccomp_tsync);
  test("seccomp kill", seccomp_kill);
  rmdir(base);
  printf("nsfast: %d failed\n", fails);
  return fails;
}
