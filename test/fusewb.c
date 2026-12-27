// FUSE の書き戻しのキャッシュ (FUSE_WRITEBACK_CACHE): WRITE の答えを待っているあいだに同じページへ write したものが、なくならないか。
// 自分でサーバーになってマウントする (root で)。はじめの fsync の WRITE を受けたら、答える前に、べつの子に同じページへ書かせる。
// もう 1 度 fsync したら、サーバーにはあとから書いたものがあり、読んでもそれが見える (Linux と同じ)。
// それから、書き戻しのキャッシュのあるなしで、いくつもの人の O_APPEND と、分けた口の write が重ならないか。短い READ の答えは
// ファイルの終わり (書き戻しのキャッシュがなければ)。ほかの人の fsync か msync が WRITE を送っているあいだの fsync は、その答えを待ってから帰る
// (Linux の fuse_sync_writes: 前の aios は、もう書いたと思って、すぐ帰った)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fuse.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>
#include "mapmix.h"

static int bad, dev;
#define CHECK(x, ...) do { if (!(x)) { bad++; printf("FAIL %d: ", __LINE__); printf(__VA_ARGS__); printf(" (errno %d)\n", errno); fflush(stdout); } } while (0)

static char store[1 << 20];
static size_t size = 3 * 4096, shown;
static int wb = 1;
static int hits, go[2], done[2], slow;

static void answer(unsigned long u, int e, const void *p, size_t n) {
  struct fuse_out_header h = { .len = sizeof h + (e ? 0 : n), .error = -e, .unique = u };
  struct iovec v[2] = { { &h, sizeof h }, { (void *)p, e ? 0 : n } };
  if (writev(dev, v, 2) < 0 && errno != ENOENT) perror("writev");
}

static void attr(struct fuse_attr *a, unsigned long id) {
  *a = (struct fuse_attr){ .ino = id, .mode = id == 1 ? S_IFDIR | 0755 : S_IFREG | 0644, .nlink = 1, .blksize = 4096, .size = id == 1 ? 0 : shown ? shown : size };
}

struct late {
  unsigned long unique, offset, size;
  char data[];
};

static void *later(void *x) {
  struct late *l = x;
  usleep(300000);
  memcpy(store + l->offset, l->data, l->size);
  struct fuse_write_out o = { .size = l->size };
  answer(l->unique, 0, &o, sizeof o);
  free(l);
  return 0;
}

static void *serve(void *x) {
  static char b[1 << 20];
  for (;;) {
    ssize_t n = read(dev, b, sizeof b);
    if (n < 0 && errno == EINTR) continue;
    if (n < (ssize_t)sizeof(struct fuse_in_header)) return x;
    struct fuse_in_header *h = (void *)b;
    void *in = h + 1;
    union {
      struct fuse_init_out init;
      struct fuse_entry_out entry;
      struct fuse_attr_out attr;
      struct fuse_open_out open;
      struct fuse_write_out write;
    } o;
    memset(&o, 0, sizeof o);
    switch (h->opcode) {
    case FUSE_INIT:
      o.init = (struct fuse_init_out){ .major = 7, .minor = 31, .max_readahead = 65536, .flags = (wb ? FUSE_WRITEBACK_CACHE : 0) | FUSE_BIG_WRITES, .max_background = 12, .congestion_threshold = 9, .max_write = 65536, .time_gran = 1 };
      answer(h->unique, 0, &o.init, sizeof o.init);
      break;
    case FUSE_LOOKUP:
      if (strcmp(in, "f")) {
        answer(h->unique, ENOENT, 0, 0);
        break;
      }
      o.entry.nodeid = 2;
      o.entry.entry_valid = o.entry.attr_valid = 1000;
      attr(&o.entry.attr, 2);
      answer(h->unique, 0, &o.entry, sizeof o.entry);
      break;
    case FUSE_GETATTR:
    case FUSE_SETATTR:
      if (h->opcode == FUSE_SETATTR && ((struct fuse_setattr_in *)in)->valid & FATTR_SIZE) size = ((struct fuse_setattr_in *)in)->size;
      o.attr.attr_valid = 1000;
      attr(&o.attr.attr, h->nodeid);
      answer(h->unique, 0, &o.attr, sizeof o.attr);
      break;
    case FUSE_OPEN:
    case FUSE_OPENDIR:
      o.open.open_flags = FOPEN_KEEP_CACHE;
      answer(h->unique, 0, &o.open, sizeof o.open);
      break;
    case FUSE_READ: {
      struct fuse_read_in *r = in;
      size_t k = r->offset >= size ? 0 : size - r->offset;
      answer(h->unique, 0, store + (k ? r->offset : 0), k < r->size ? k : r->size);
      break;
    }
    case FUSE_WRITE: {
      struct fuse_write_in *w = in;
      if (w->offset + w->size > sizeof store) {
        answer(h->unique, EFBIG, 0, 0);
        break;
      }
      if (wb && !hits++) {
        // 書く子に知らせて、書き終わるのを待つ (その write が WRITE を待つつくりなら、待たずに進む)
        char c = 0;
        struct timeval t = { 2, 0 };
        fd_set s;
        FD_ZERO(&s);
        FD_SET(done[0], &s);
        if (write(go[1], "x", 1) != 1 || select(done[0] + 1, &s, 0, 0, &t) != 1 || read(done[0], &c, 1) != 1) printf("the writer waits for the server\n");
      }
      if (slow) {
        // 答えるのは、べつのスレッドで (FSYNC は、すぐに答える)
        struct late *l = malloc(sizeof *l + w->size);
        *l = (struct late){ h->unique, w->offset, w->size };
        memcpy(l->data, w + 1, w->size);
        pthread_t t;
        pthread_create(&t, 0, later, l);
        pthread_detach(t);
        break;
      }
      if (!wb) usleep(200);
      memcpy(store + w->offset, w + 1, w->size);
      if (w->offset + w->size > size) size = w->offset + w->size;
      o.write.size = w->size;
      answer(h->unique, 0, &o.write, sizeof o.write);
      break;
    }
    case FUSE_FORGET:
    case FUSE_BATCH_FORGET:
      break;
    case FUSE_FLUSH:
    case FUSE_FSYNC:
    case FUSE_RELEASE:
    case FUSE_RELEASEDIR:
      answer(h->unique, 0, 0, 0);
      break;
    case FUSE_DESTROY:
      answer(h->unique, 0, 0, 0);
      return x;
    default:
      answer(h->unique, ENOSYS, 0, 0);
    }
  }
}

static char at[] = "/tmp/fusewb.XXXXXX", p[64];
static pthread_t t;

static int up(void) {
  char opt[100];
  dev = open("/dev/fuse", O_RDWR | O_CLOEXEC);
  sprintf(opt, "fd=%d,rootmode=40000,user_id=0,group_id=0", dev);
  if (dev < 0 || mount("fusewb", at, "fuse", 0, opt)) return perror("mount"), 1;
  pthread_create(&t, 0, serve, 0);
  return 0;
}

static void down(void) {
  CHECK(!umount(at), "umount");
  pthread_join(t, 0);
  close(dev);
}

// 4 人が 10 バイトずつ 50 回。append でなければ、分けた口で
static void many(int append) {
  int fd = open(p, O_RDWR | O_TRUNC | (append ? O_APPEND : 0));
  CHECK(fd >= 0, "open");
  for (int k = 0; k < 4; k++)
    if (!fork()) {
      int f = append ? open(p, O_WRONLY | O_APPEND) : fd;
      char b[11];
      for (int i = 0; i < 50; i++) {
        sprintf(b, "%c%08d\n", 'a' + k, i);
        if (write(f, b, 10) != 10) _exit(1);
      }
      close(f);
      _exit(0);
    }
  int st, sum = 0, seen[4] = { 0 };
  while (wait(&st) > 0) sum += st;
  CHECK(!sum && !fsync(fd), "the writers");
  CHECK(size == 2000, "%zu bytes (writeback %d, append %d)", size, wb, append);
  for (int i = 0; i < 200; i++) {
    int k = store[i * 10] - 'a';
    if (k >= 0 && k < 4) seen[k] += atoi(store + i * 10 + 1) == seen[k];
  }
  CHECK(seen[0] == 50 && seen[1] == 50 && seen[2] == 50 && seen[3] == 50, "%d %d %d %d of 50 (writeback %d, append %d)", seen[0], seen[1], seen[2], seen[3], wb, append);
  close(fd);
}

// ほかの人が fsync か msync (map) で送っている WRITE の答えを、fsync は待つか
static void waits(int map) {
  int st, fd = open(p, O_RDWR);
  store[7] = '.';
  slow = 1;
  pid_t kid = fork();
  if (!kid) {
    if (!map) _exit(pwrite(fd, "m", 1, 7) != 1 || fsync(fd));
    char *m = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    m[7] = 'm';
    _exit(msync(m, 4096, MS_SYNC) != 0);
  }
  usleep(100000);
  CHECK(!fsync(fd), "fsync");
  CHECK(store[7] == 'm', "fsync came back before the WRITE of another process (map %d) was answered: %c", map, store[7]);
  CHECK(waitpid(kid, &st, 0) == kid && !st, "the other process: %x", st);
  close(fd);
  slow = 0;
}

// 写しに書いたものが、最後に終わるスレッドといっしょに消えず、サーバーにとどくか
static void lasts(void) {
  for (int i = 0; i < 6; i++) {
    CHECK(!mix_last(p, i & 1), "the last thread (writeback %d)", wb);
    CHECK(store[1] == 'y' && store[8197] == 'z', "the server has %c %c (writeback %d)", store[1], store[8197], wb);
  }
}

int main(void) {
  char b[4097] = { 0 }, c;
  if (unshare(CLONE_NEWNS) || mount("none", "/", 0, MS_REC | MS_PRIVATE, 0)) return perror("unshare"), 2;
  CHECK(mkdtemp(at) && !pipe(go) && !pipe(done), "set up");
  if (up()) return 2;
  sprintf(p, "%s/f", at);
  memset(store, '.', sizeof store);
  int fd = open(p, O_RDWR);
  CHECK(fd >= 0, "open");
  pid_t kid = fork();
  if (!kid) {
    close(go[1]);
    _exit(read(go[0], &c, 1) != 1 || pwrite(fd, "second", 6, 4096 + 10) != 6 || write(done[1], "x", 1) != 1);
  }
  memset(b, '1', 4096);
  CHECK(pwrite(fd, b, 4096, 4096) == 4096, "write");
  CHECK(!fsync(fd), "fsync");
  int st;
  CHECK(waitpid(kid, &st, 0) == kid && !st, "the other writer: %x", st);
  CHECK(pread(fd, b, 4096, 4096) == 4096 && !memcmp(b, "1111111111second1111", 20), "read %.20s", b);
  CHECK(!fsync(fd), "fsync");
  CHECK(!memcmp(store + 4096, "1111111111second1111", 20), "the server has %.20s", store + 4096);
  CHECK(hits >= 2, "%d WRITEs", hits);
  close(fd);
  many(1);
  many(0);
  waits(0);
  waits(1);
  lasts();
  down();
  wb = 0;
  size = 100;
  if (up()) return 2;
  many(1);
  many(0);
  waits(1);
  lasts();
  down();
  // 大きさは 5000 と言うのに、中身は 100
  size = 100;
  shown = 5000;
  if (up()) return 2;
  fd = open(p, O_RDONLY);
  CHECK(read(fd, b, 4096) == 100, "a short READ is the end");
  CHECK(read(fd, b, 4096) == 0, "after the end");
  close(fd);
  down();
  rmdir(at);
  printf("%s\n", bad ? "FAIL" : "ok");
  return bad != 0;
}
