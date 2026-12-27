// ユーザーのメモリを写すあいだに、カーネルが眠るとき: 渡した番地が FUSE のファイルの写しなら、サーバーが答えるまで写しは
// 終わらない。サーバーはふつうの人が (user namespace で) 書けて、答える前に、同じソケットや同じ IPC に好きなことができる。
// Linux は、写すあいだロックを持たないか、写したあとに確かめなおす
// 使い方: copysleep (root でなくてよい)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/filter.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/msg.h>
#include <sys/sem.h>
#include <sys/shm.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad, dev;
#define CHECK(c, ...) do { int e_ = errno; if (!(c)) { bad++; printf("FAIL %d: ", __LINE__); printf(__VA_ARGS__); printf(" (%s)\n", strerror(e_)); } } while (0)

#define STEP (1 << 20)
#define N 64
static char *map, data[N][4096];
static void (*volatile act)(void);
static volatile int acted, pages;

struct in { uint32_t len, op; uint64_t unique, node; uint32_t uid, gid, pid, pad; };

static void answer(uint64_t unique, int err, const void *p, size_t n) {
  char b[sizeof(struct { uint32_t l; int32_t e; uint64_t u; }) + 4096];
  uint32_t len = 16 + n;
  int32_t e = -err;
  memcpy(b, &len, 4), memcpy(b + 4, &e, 4), memcpy(b + 8, &unique, 8), memcpy(b + 16, p, n);
  if (write(dev, b, len) != len) perror("answer");
}

static void *serve(void *arg) {
  static char b[70000];
  for (;;) {
    ssize_t n = read(dev, b, sizeof b);
    if (n < 0) {
      if (errno == EINTR || errno == ENOENT) continue;
      return 0;
    }
    struct in *h = (void *)b;
    uint64_t *a = (void *)(b + 40);
    char o[4096] = { 0 };
    uint64_t *q = (void *)o;
    uint32_t *w = (void *)o;
    switch (h->op) {
    case 26: // INIT (7.31、readahead なし)
      w[0] = 7, w[1] = 31, w[5] = 4096;
      answer(h->unique, 0, o, 64);
      break;
    case 3: // GETATTR: ふつうのファイル
      q[0] = 1000, q[2] = 1, q[3] = (uint64_t)N * STEP;
      w[(16 + 60) / 4] = 0100600, w[(16 + 64) / 4] = 1, w[(16 + 80) / 4] = 4096;
      answer(h->unique, 0, o, 104);
      break;
    case 14: // OPEN
      answer(h->unique, 0, o, 16);
      break;
    case 15: { // READ
      int k = a[1] / STEP;
      void (*f)(void) = act;
      if (f) act = 0, f(), acted++;
      answer(h->unique, 0, a[1] % STEP ? o : data[k], 4096);
      break;
    }
    case 2: case 42: case 36: break;
    case 18: case 25: answer(h->unique, 0, 0, 0); break;
    default: answer(h->unique, ENOSYS, 0, 0);
    }
  }
}

// まだ読んでいないページ (中身は p)。さわると、サーバーが f をしてから答える
static void *fresh(const void *p, size_t n, void (*f)(void)) {
  int k = pages++;
  if (p) memcpy(data[k], p, n);
  acted = 0;
  act = f;
  return map + (size_t)k * STEP;
}
#define DONE() CHECK(acted == 1, "the copy did not wait for the server")

static int s;
static void on_sock(void) {
  int v = 1;
  socklen_t l = sizeof v;
  struct stat st;
  struct pollfd p = { s, POLLIN };
  getsockopt(s, SOL_SOCKET, SO_TYPE, &v, &l);
  fstat(s, &st);
  poll(&p, 1, 0);
}
static void on_sock_set(void) {
  int v = 1;
  on_sock();
  setsockopt(s, SOL_SOCKET, SO_BROADCAST, &v, 4);
}

// raw のソケットは、root なら namespace を分ける前に (aios では、はじめの namespace の root だけのもの)
static int raw[4], raws;
static int mk(int type, int proto) {
  return type == SOCK_RAW && raws ? raw[--raws] : socket(AF_INET, type, proto);
}

static void sockets(int type, int proto) {
  struct sock_filter f[] = { { 6, 0, 0, 0xffff } };
  struct sockaddr_in a = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK), .sin_port = htons(9) };
  s = mk(type, proto);
  if (s < 0) { CHECK(0, "socket %d %d", type, proto); return; }
  struct sock_fprog p = { 1, fresh(f, sizeof f, on_sock) };
  int r = setsockopt(s, SOL_SOCKET, SO_ATTACH_FILTER, &p, sizeof p);
  CHECK(!r, "SO_ATTACH_FILTER %d", type);
  DONE();
  p.filter = (void *)8;
  r = setsockopt(s, SOL_SOCKET, SO_ATTACH_FILTER, &p, sizeof p);
  CHECK(r == -1 && errno == EFAULT, "a filter nowhere: %d", r);
  p.filter = f, p.len = 0;
  r = setsockopt(s, SOL_SOCKET, SO_ATTACH_FILTER, &p, sizeof p);
  CHECK(r == -1 && errno == EINVAL, "an empty filter: %d", r);
  p.len = 1;
  r = setsockopt(s, SOL_SOCKET, SO_ATTACH_FILTER, &p, sizeof p - 1);
  CHECK(r == -1 && errno == EINVAL, "a short sock_fprog: %d", r);
  r = setsockopt(s, SOL_SOCKET, SO_ATTACH_FILTER, &p, sizeof p + 8);
  CHECK(r == -1 && errno == EINVAL, "a long sock_fprog: %d", r);
  // 口がないので送れないが、名前は先に写す
  sendto(s, "\10\0\0\0\0\0\0", 8, MSG_DONTWAIT, fresh(&a, sizeof a, on_sock_set), sizeof a);
  DONE();
  struct iovec iov = { "\10\0\0\0\0\0\0", 8 };
  struct msghdr m = { .msg_name = fresh(&a, sizeof a, on_sock_set), .msg_namelen = sizeof a, .msg_iov = &iov, .msg_iovlen = 1 };
  sendmsg(s, &m, MSG_DONTWAIT);
  DONE();
  a.sin_addr.s_addr = INADDR_ANY, a.sin_port = 0;
  close(s); // UDP は送ろうとしただけで bind される
  s = mk(type, proto);
  r = bind(s, fresh(&a, sizeof a, on_sock_set), sizeof a);
  CHECK(!r, "bind");
  DONE();
  socklen_t l = sizeof a;
  struct sockaddr_in *o = fresh(0, 0, on_sock_set);
  r = getsockname(s, (void *)o, &l);
  CHECK(!r && o->sin_family == AF_INET, "getsockname");
  DONE();
  close(s);
}

// 受けるのを待っているあいだに、ほかのスレッドが同じソケットを使う
static void none(int sig) {}
static volatile int waiting;
static void *receiver(void *kind) {
  char b[64];
  waiting = gettid();
  ssize_t r = kind ? recvfrom(s, b, sizeof b, 0, 0, 0) : read(s, b, sizeof b);
  return (void *)(r < 0 ? (long)-errno : r);
}
static void receivers(int type, int proto) {
  int heard = 0;
  for (long k = 0; k < 2; k++) {
    pthread_t t;
    void *r;
    s = mk(type, proto);
    char b[64];
    while (recv(s, b, sizeof b, MSG_DONTWAIT) >= 0);
    waiting = 0;
    pthread_create(&t, 0, receiver, (void *)k);
    while (!waiting) usleep(1000);
    usleep(20000);
    on_sock_set();
    struct sockaddr_in a;
    socklen_t l = sizeof a;
    CHECK(!getsockname(s, (void *)&a, &l), "getsockname while another thread waits");
    pthread_kill(t, SIGUSR1);
    pthread_join(t, &r);
    close(s);
    // 生のソケットには、この機械に来たほかの人のものもとどく: そのときはやりなおす
    if (type == SOCK_RAW && (long)r > 0 && heard++ < 5) {
      k--;
      continue;
    }
    CHECK((long)r == -EINTR, "the receiver: %ld", (long)r);
  }
}

static int id, id2;
static void rm_sem(void) { semctl(id, 0, IPC_RMID), semctl(id2, 0, IPC_RMID); }
static void rm_msg(void) { msgctl(id, IPC_RMID, 0), msgctl(id2, IPC_RMID, 0); }
static void rm_shm(void) { shmctl(id, IPC_RMID, 0), shmctl(id2, IPC_RMID, 0); }

static void ipc(void) {
  static char ds[4096];
  unsigned short v[400] = { 1, 2, 3 };
#define SEMS() (id2 = semget(IPC_PRIVATE, 400, 0600), id = semget(IPC_PRIVATE, 400, 0600))
#define MSGS() (id2 = msgget(IPC_PRIVATE, 0600), id = msgget(IPC_PRIVATE, 0600))
#define SHMS() (id2 = shmget(IPC_PRIVATE, 4096, 0600), id = shmget(IPC_PRIVATE, 4096, 0600))
#define GONE(make, call, want) do { make; int hi = id; errno = 0; long r = call; \
    CHECK(want ? r == -1 && errno == want : r == 0, "%s: %ld", #call, r); DONE(); (void)hi; } while (0)
  GONE(SEMS(), semctl(id, 0, SETALL, fresh(v, sizeof v, rm_sem)), EIDRM);
  GONE(SEMS(), semctl(id, 0, GETALL, fresh(0, 0, rm_sem)), 0);
  GONE(SEMS(), semctl(id, 0, IPC_SET, fresh(ds, 256, rm_sem)), EINVAL);
  GONE(SEMS(), semctl(id, 0, IPC_STAT, fresh(0, 0, rm_sem)), 0);
  GONE(MSGS(), msgctl(id, IPC_SET, fresh(ds, 256, rm_msg)), EINVAL);
  GONE(MSGS(), msgctl(id, IPC_STAT, fresh(0, 0, rm_msg)), 0);
  GONE(MSGS(), msgsnd(id, fresh("\1\0\0\0\0\0\0\0hello", 16, rm_msg), 5, 0), EINVAL);
  GONE(SHMS(), shmctl(id, IPC_SET, fresh(ds, 256, rm_shm)), EINVAL);
  GONE(SHMS(), shmctl(id, IPC_STAT, fresh(0, 0, rm_shm)), 0);
  // 番号を返すもの: 写す前の番号
  int at;
#define STAT(make, info, stat, rm, buf) do { make; at = info; errno = 0; int want = id > id2 ? id : id2; long r = stat; \
    CHECK(r == want, "%s: %ld, not %d", #stat, r, want); DONE(); \
    make; int hi = info; r = 0; } while (0)
  STAT(SEMS(), semctl(0, 0, SEM_INFO, ds), semctl(at, 0, SEM_STAT, fresh(0, 0, rm_sem)), rm_sem, ds);
  long r = semctl(0, 0, SEM_INFO, fresh(0, 0, rm_sem));
  CHECK(r >= 1, "SEM_INFO: %ld", r);
  DONE();
  STAT(MSGS(), msgctl(0, MSG_INFO, (void *)ds), msgctl(at, MSG_STAT, fresh(0, 0, rm_msg)), rm_msg, ds);
  r = msgctl(0, MSG_INFO, fresh(0, 0, rm_msg));
  CHECK(r >= 1, "MSG_INFO: %ld", r);
  DONE();
  STAT(SHMS(), shmctl(0, SHM_INFO, (void *)ds), shmctl(at, SHM_STAT, fresh(0, 0, rm_shm)), rm_shm, ds);
  r = shmctl(0, SHM_INFO, fresh(0, 0, rm_shm));
  CHECK(r >= 1, "SHM_INFO: %ld", r);
  DONE();
}

// msgrcv と msgsnd が待っているあいだに、ほかの IPC の namespace ができたり消えたりする
static void ipc_spaces(void) {
  int q = msgget(IPC_PRIVATE, 0600);
  struct { long t; char b[8192]; } m = { 1 };
  pid_t rx = fork();
  if (!rx) _exit(msgrcv(q, &m, sizeof m.b, 2, 0) == 3 ? 0 : 1);
  while (msgsnd(q, &m, sizeof m.b, IPC_NOWAIT) == 0);
  pid_t tx = fork();
  if (!tx) _exit(msgsnd(q, &m, sizeof m.b, 0) ? 1 : 0);
  usleep(50000);
  pid_t k[24];
  for (int i = 0; i < 24; i++)
    if (!(k[i] = fork())) {
      if (unshare(CLONE_NEWIPC) || msgget(IPC_PRIVATE, 0600) < 0) _exit(1);
      usleep(50000);
      _exit(0);
    }
  int st;
  for (int i = 0; i < 24; i++) {
    waitpid(k[i], &st, 0);
    CHECK(!st, "a child with its own IPC namespace: %x", st);
  }
  CHECK(msgrcv(q, &m, sizeof m.b, 1, 0) == sizeof m.b, "msgrcv");
  waitpid(tx, &st, 0);
  CHECK(!st, "the waiting msgsnd: %x", st);
  while (msgrcv(q, &m, sizeof m.b, 1, IPC_NOWAIT) >= 0);
  m.t = 2;
  CHECK(!msgsnd(q, &m, 3, 0), "msgsnd");
  waitpid(rx, &st, 0);
  CHECK(!st, "the waiting msgrcv: %x", st);
  msgctl(q, IPC_RMID, 0);
}

static void put(const char *f, const char *t) {
  int d = open(f, O_WRONLY);
  if (d < 0 || write(d, t, strlen(t)) < 0) CHECK(0, "%s", f);
  close(d);
}

int main(void) {
  setvbuf(stdout, 0, _IONBF, 0);
  char f[] = "/tmp/f", t[64], o[128];
  int uid = getuid(), gid = getgid();
  while (raws < 4 && (raw[raws] = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP)) >= 0) raws++;
  if (unshare(CLONE_NEWUSER | CLONE_NEWNS | CLONE_NEWNET | CLONE_NEWIPC)) { perror("unshare"); return 1; }
  put("/proc/self/setgroups", "deny");
  snprintf(t, sizeof t, "0 %d 1", uid), put("/proc/self/uid_map", t);
  snprintf(t, sizeof t, "0 %d 1", gid), put("/proc/self/gid_map", t);
  if (mount("copysleep", "/tmp", "tmpfs", 0, 0)) { perror("tmpfs"); return 1; }
  close(open(f, O_CREAT | O_RDWR, 0600));
  dev = open("/dev/fuse", O_RDWR | O_CLOEXEC);
  snprintf(o, sizeof o, "fd=%d,rootmode=100000,user_id=0,group_id=0", dev);
  if (dev < 0 || mount("copysleep", f, "fuse", MS_NOSUID | MS_NODEV, o)) { perror("copysleep: no FUSE here"); return 1; }
  pthread_t th;
  pthread_create(&th, 0, serve, 0);
  int d = open(f, O_RDWR);
  struct stat st;
  fstat(d, &st); // 大きさを聞いておく
  map = mmap(0, (size_t)N * STEP, PROT_READ | PROT_WRITE, MAP_PRIVATE, d, 0);
  if (d < 0 || map == MAP_FAILED) { perror("map"); return 1; }
  madvise(map, (size_t)N * STEP, MADV_RANDOM);
  struct sigaction sa = { .sa_handler = none };
  sigaction(SIGUSR1, &sa, 0);
  sockets(SOCK_RAW, IPPROTO_ICMP);
  sockets(SOCK_DGRAM, 0);
  receivers(SOCK_RAW, IPPROTO_ICMP);
  receivers(SOCK_DGRAM, 0);
  ipc();
  ipc_spaces();
  munmap(map, (size_t)N * STEP);
  close(d);
  printf(bad ? "copysleep: %d bad\n" : "copysleep: ok\n", bad);
  return bad != 0;
}
