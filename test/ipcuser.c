// System V の IPC (共有メモリ、メッセージの列、セマフォ) の持ち主と許しを、ユーザーの namespace の中と外から (カーネル: ipc.rs。
// Linux の ipc/util.c の ipcperms、ipcctl_obtain_check、ipc_update_perm、kernel_to_ipc64_perm)。root でだけ
//   持ち主の番号は、見る人の namespace の番号で (中の 0 は、外の 100000)。IPC_SET の番号も中のもの、地図になければ EINVAL
//   IPC の namespace を作ったユーザーの namespace の CAP_IPC_OWNER と CAP_SYS_ADMIN が効く。その外のものには効かない
//   中に写っていない人は、作ることも、持ち主にすることもできない (EOVERFLOW: Linux 7.5 から。7.4 までは "old" と出す)
// それと、65536 個写した中 (コンテナ) の 65534 (nobody) は、写っていない番号と同じに見えるが、写っている: 中の root は、nobody の
// ファイルには力があり、写っていない人のファイルにはない
// test/ldiff.sh --root ipcuser で Linux とくらべる。gcc -O2 -static -o ipcuser test/ipcuser.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <sched.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/mman.h>
#include <sys/msg.h>
#include <sys/sem.h>
#include <sys/shm.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad, old;
__attribute__((format(printf, 5, 6))) static void T(const char *what, const char *at, const char *want, const char *was, const char *f, ...) {
  char g[400];
  va_list a;
  va_start(a, f);
  vsnprintf(g, sizeof g, f, a);
  va_end(a);
  if (!strcmp(g, want)) printf("%s %s: %s\n", what, at, g);
  else if (was && !strcmp(g, was)) printf("%s %s: old (%s)\n", what, at, g), old++;
  else printf("%s %s: %s  <- want %s\n", what, at, g, want), bad++;
  fflush(stdout);
}

union arg { int val; struct semid_ds *b; };
struct kind {
  const char *name;
  int (*get)(key_t k, int f);
  int (*ctl)(int id, int cmd, struct ipc_perm *p);
  int (*use)(int id);
};
static int shm_get(key_t k, int f) { return shmget(k, 4096, f); }
static int msg_get(key_t k, int f) { return msgget(k, f); }
static int sem_get(key_t k, int f) { return semget(k, 1, f); }
static int shm_ctl(int id, int c, struct ipc_perm *p) {
  struct shmid_ds d = {0};
  if (c == IPC_SET) d.shm_perm = *p;
  int r = shmctl(id, c, &d);
  if (c == IPC_STAT) *p = d.shm_perm;
  return r;
}
static int msg_ctl(int id, int c, struct ipc_perm *p) {
  struct msqid_ds d = {0};
  if (c == IPC_SET) d.msg_perm = *p, d.msg_qbytes = 100;
  int r = msgctl(id, c, &d);
  if (c == IPC_STAT) *p = d.msg_perm;
  return r;
}
static int sem_ctl(int id, int c, struct ipc_perm *p) {
  struct semid_ds d = {0};
  if (c == IPC_SET) d.sem_perm = *p;
  int r = semctl(id, 0, c, (union arg){.b = &d});
  if (c == IPC_STAT) *p = d.sem_perm;
  return r;
}
static int shm_use(int id) {
  void *m = shmat(id, 0, 0);
  return m == (void *)-1 ? -1 : shmdt(m);
}
static int msg_use(int id) {
  struct { long t; char c[4]; } m = {1, "abc"};
  return msgsnd(id, &m, 4, IPC_NOWAIT);
}
static int sem_use(int id) { return semctl(id, 0, SETVAL, (union arg){.val = 1}); }
static const struct kind K[] = {{"shm", shm_get, shm_ctl, shm_use}, {"msg", msg_get, msg_ctl, msg_use}, {"sem", sem_get, sem_ctl, sem_use}};

static const char *e(int r) {
  static char b[8][24];
  static int k;
  if (r >= 0) return "ok";
  char *o = b[k = (k + 1) % 8];
  return errno == EACCES ? "EACCES" : errno == EPERM ? "EPERM" : errno == EINVAL ? "EINVAL" : errno == EOVERFLOW ? "EOVERFLOW" : (snprintf(o, 24, "errno %d", errno), o);
}
static const char *ids(const struct kind *k, int id) {
  static char b[4][80];
  static int n;
  struct ipc_perm p;
  char *o = b[n = (n + 1) % 4];
  if (k->ctl(id, IPC_STAT, &p) < 0) snprintf(o, 80, "stat %s", e(-1));
  else snprintf(o, 80, "%d %d %d %d %o", (int)p.uid, (int)p.gid, (int)p.cuid, (int)p.cgid, p.mode & 0777);
  return o;
}
static const char *set(const struct kind *k, int id, int uid, int gid, int mode) {
  struct ipc_perm p = {.uid = uid, .gid = gid, .mode = mode};
  return e(k->ctl(id, IPC_SET, &p));
}
// /proc/sysvipc の、その番号の行の uid gid cuid cgid
static const char *line(const struct kind *k, int id) {
  static char b[80];
  char p[64], l[512];
  snprintf(p, sizeof p, "/proc/sysvipc/%s", k->name);
  FILE *f = fopen(p, "r");
  strcpy(b, "no line");
  while (f && fgets(l, sizeof l, f)) {
    long v[12] = {0};
    int key, i, q = *k->name == 's' && k->name[1] == 'h' ? 7 : k->name[0] == 'm' ? 7 : 4;
    int m;
    if (sscanf(l, "%d %d %o", &key, &i, &m) != 3 || i != id) continue;
    char *s = l, *t;
    for (int c = 0; c < 12 && (t = strtok(s, " \n")); c++, s = 0) v[c] = atol(t);
    snprintf(b, sizeof b, "%ld %ld %ld %ld", v[q], v[q + 1], v[q + 2], v[q + 3]);
  }
  if (f) fclose(f);
  return b;
}
static void map(int pid, const char *f, const char *s) {
  char p[64];
  snprintf(p, sizeof p, "/proc/%d/%s", pid, f);
  int fd = open(p, O_WRONLY);
  if (fd < 0 || write(fd, s, strlen(s)) < 0) printf("cannot write %s: %s\n", p, strerror(errno)), bad++;
  close(fd);
}
static void be(int uid) {
  if (setgroups(0, 0) || setresgid(uid, uid, uid) || setresuid(uid, uid, uid)) printf("cannot be %d\n", uid), bad++;
}
// 別のプロセスで uid になって (0 なら、そのまま)
static const char *as(int uid, const char *(*f)(const struct kind *, int), const struct kind *k, int id) {
  static char *m;
  if (!m) m = mmap(0, 4096, 3, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  fflush(stdout);
  int p = fork();
  if (!p) {
    if (uid) be(uid);
    strcpy(m, f(k, id));
    _exit(0);
  }
  waitpid(p, 0, 0);
  return m;
}
static const char *use(const struct kind *k, int id) { return e(k->use(id)); }
static const char *del(const struct kind *k, int id) { return e(k->ctl(id, IPC_RMID, 0)); }
static const char *mine(const struct kind *k, int f) {
  static char b[40];
  snprintf(b, sizeof b, "%d", k->get(IPC_PRIVATE, f));
  return b;
}

// 書いた順に 1 つずつ動かして、答えを ", " で並べる (関数の引数の中で呼ぶと、順は決まっていない)
static char out[400];
static const char *add(const char *a) {
  if (*out) strcat(out, ", ");
  return strcat(out, a);
}
#define SEQ(a, ...) (*out = 0, add(a), ##__VA_ARGS__, out)

// ユーザーの namespace (中の 0..999 は外の 100000..100999) の中で。outer は外の root が作った 0600 のもの
struct share { int made[3], other[3], stay; };
static void inside(const char *in, struct share *s, int *outer, int own) {
  char w[64];
  for (int i = 0; i < 3; i++) {
    const struct kind *k = &K[i];
    snprintf(w, sizeof w, "%s %s", k->name, in);
    int a = s->made[i] = k->get(0x7100 + own, IPC_CREAT | IPC_EXCL | 0640);
    T(w, "made", "0 0 0 0 640, 0 0 0 0", 0, "%s", SEQ(ids(k, a), add(line(k, a))));
    T(w, "given", "ok, 5 6 0 0 600", 0, "%s", SEQ(set(k, a, 5, 6, 0600), add(ids(k, a))));
    T(w, "to no one", "EINVAL, EINVAL, EINVAL, 5 6 0 0 600", 0, "%s", SEQ(set(k, a, 5000, 0, 0600), add(set(k, a, 0, 5000, 0600)), add(set(k, a, -1, 0, 0600)), add(ids(k, a))));
    // 中の 5 は持ち主、7 はほかの人
    T(w, "used by 5 and 7", "ok, EACCES, EPERM", 0, "%s", SEQ(as(5, use, k, a), add(as(7, use, k, a)), add(as(7, del, k, a))));
    // 5 の作った 0600 のもの: 中の root は、その IPC の namespace が自分たちのものなら、使えて消せる
    int b = atoi(as(5, mine, k, 0600));
    T(w, "root on 5's", own ? "ok, 5 5 5 5 600, ok, ok" : "EACCES, stat EACCES, EPERM, EPERM", 0, "%s", SEQ(use(k, b), add(ids(k, b)), add(set(k, b, 5, 5, 0600)), add(del(k, b))));
    if (!own) as(5, del, k, b);
    if (!own) T(w, "outer root's", "EACCES, EPERM, EPERM", 0, "%s", SEQ(use(k, outer[i]), add(set(k, outer[i], 0, 0, 0666)), add(del(k, outer[i]))));
    s->other[i] = k->get(IPC_PRIVATE, 0600);
  }
}

static int run(int own) {
  struct share *s = mmap(0, 4096, 3, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
  int outer[3], go[2], done[2], st;
  char c, w[64];
  const char *in = own ? "inside" : "in the outer ipc ns";
  for (int i = 0; i < 3; i++) outer[i] = K[i].get(IPC_PRIVATE, 0600);
  if (pipe(go) || pipe(done)) return 1;
  int p = fork();
  if (!p) {
    if (unshare(CLONE_NEWUSER | (own ? CLONE_NEWIPC : 0))) printf("unshare: %s\n", strerror(errno)), _exit(9);
    if (write(done[1], "m", 1) < 0 || read(go[0], &c, 1) < 0) _exit(8);
    be(0);
    inside(in, s, outer, own);
    if (write(done[1], "d", 1) < 0 || read(go[0], &c, 1) < 0) _exit(8);
    // 外の人の作ったものは、中からは 65534
    if (own)
      for (int i = 0; i < 3; i++) {
        snprintf(w, sizeof w, "%s %s", K[i].name, in);
        if (s->stay) T(w, "outer root's here", "none", "65534 65534 65534 65534 666, 65534 65534 65534 65534", "%s", SEQ(ids(&K[i], s->made[i]), add(line(&K[i], s->made[i]))));
      }
    _exit(bad);
  }
  if (read(done[0], &c, 1) != 1) return waitpid(p, &st, 0), 1;
  map(p, "uid_map", "0 100000 1000\n");
  map(p, "gid_map", "0 100000 1000\n");
  if (write(go[1], "g", 1) < 0 || read(done[0], &c, 1) != 1) return 1;
  // 外の root から
  int q = fork();
  if (!q) {
    bad = 0;
    char ns[64];
    snprintf(ns, sizeof ns, "/proc/%d/ns/ipc", p);
    if (own && setns(open(ns, O_RDONLY), CLONE_NEWIPC)) printf("setns: %s\n", strerror(errno)), bad++;
    for (int i = 0; i < 3; i++) {
      const struct kind *k = &K[i];
      snprintf(w, sizeof w, "%s %s", k->name, own ? "from outside" : "of the user ns");
      T(w, "seen", "100005 100006 100000 100000 600, 100005 100006 100000 100000", 0, "%s", SEQ(ids(k, s->made[i]), add(line(k, s->made[i]))));
      T(w, "used by root, 5, 100005", "ok, EACCES, ok", 0, "%s", SEQ(use(k, s->made[i]), add(as(5, use, k, s->made[i])), add(as(100005, use, k, s->made[i]))));
      if (own) {
        // 中に写っていない人のもの
        T(w, "given to 5", "EOVERFLOW, 100005 100006 100000 100000 600", "ok, 5 5 100000 100000 600", "%s", SEQ(set(k, s->made[i], 5, 5, 0600), add(ids(k, s->made[i]))));
        int n = k->get(IPC_PRIVATE, 0666);
        *out = 0, add(e(n)), add(e(k->get(0x7200, IPC_CREAT | 0666)));
        T(w, "made by root", "EOVERFLOW, EOVERFLOW", "ok, ok", "%s", out);
        k->ctl(s->made[i], IPC_RMID, 0);
        s->made[i] = n;
        s->stay = n >= 0;
      } else k->ctl(s->made[i], IPC_RMID, 0);
      k->ctl(s->other[i], IPC_RMID, 0);
    }
    _exit(bad);
  }
  waitpid(q, &st, 0);
  bad += WIFEXITED(st) ? WEXITSTATUS(st) : 1;
  if (write(go[1], "g", 1) < 0) return 1;
  waitpid(p, &st, 0);
  bad += WIFEXITED(st) ? WEXITSTATUS(st) : 1;
  for (int i = 0; i < 3; i++) K[i].ctl(outer[i], IPC_RMID, 0);
  return 0;
}

static int files(void) {
  const char *f[] = {"/tmp/ipcuser.nobody", "/tmp/ipcuser.nomap"};
  int go[2], up[2], st;
  char c;
  if (pipe(go) || pipe(up)) return 1;
  for (int i = 0; i < 2; i++) {
    int fd = open(f[i], O_CREAT | O_RDWR | O_TRUNC, 0600);
    if (fd < 0 || fchown(fd, i ? 300000 : 165534, i ? 300000 : 165534)) return perror(f[i]), 1;
    close(fd);
  }
  int p = fork();
  if (!p) {
    if (unshare(CLONE_NEWUSER) || write(up[1], "m", 1) < 0 || read(go[0], &c, 1) < 0) _exit(9);
    be(0);
    for (int i = 0; i < 2; i++) {
      struct stat a;
      stat(f[i], &a);
      int fd = open(f[i], O_RDWR);
      *out = 0, add(e(fd)), add(e(chmod(f[i], 0640))), add(e(chown(f[i], 7, 7)));
      T("file", i ? "of no one here" : "of nobody", i ? "65534 65534: EACCES, EPERM, EPERM" : "65534 65534: ok, ok, ok", 0, "%d %d: %s", a.st_uid, a.st_gid, out);
    }
    _exit(bad);
  }
  if (read(up[0], &c, 1) != 1) return 1;
  bad = 0;
  map(p, "uid_map", "0 100000 65536\n");
  map(p, "gid_map", "0 100000 65536\n");
  if (write(go[1], "g", 1) < 0) return 1;
  waitpid(p, &st, 0);
  unlink(f[0]), unlink(f[1]);
  return WIFEXITED(st) ? WEXITSTATUS(st) : 1;
}

int main(void) {
  if (geteuid()) return puts("skip: not root"), 0;
  bad += run(1);
  bad += run(0);
  int n = bad;
  int m = files();
  bad = n + m;
  printf("%d failed\n", bad);
  return bad != 0;
}
