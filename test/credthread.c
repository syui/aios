// SO_PASSCRED_THREAD (88) と SCM_CREDENTIALS_THREAD (6)。Linux 7.5 から: 受けたものに、送ったスレッドの番号の struct ucred を足す
// (SCM_CREDENTIALS の番号はプロセスのもの)。並びは CREDENTIALS、CREDENTIALS_THREAD、RIGHTS、PIDFD。AF_UNIX だけ (ほかは
// EOPNOTSUPP)。stream は、ちがうスレッドが書いたものをつなげない。
//   7.4 までの Linux にはない (ENOPROTOOPT: 「ない」と出して終わる)。思ったものとちがえば、その数を終わりの番号に
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <unistd.h>

#define PASSCRED_THREAD 88
#define CREDENTIALS_THREAD 6
#define PASSPIDFD 76

static int fails, tid;

static void is(const char *what, const char *got, const char *want) {
  int ok = !strcmp(got, want);
  printf("%s %s: %s\n", ok ? "ok" : "FAIL", what, got);
  if (!ok) printf("     want %s\n", want), fails++;
}

static int set(int s, int opt, int v) { return setsockopt(s, SOL_SOCKET, opt, &v, sizeof v) ? errno : 0; }

static const char *get(int s) {
  static char b[64];
  int v = -1;
  socklen_t l = sizeof v;
  if (getsockopt(s, SOL_SOCKET, PASSCRED_THREAD, &v, &l)) return strerror(errno);
  snprintf(b, sizeof b, "%d (%u)", v, l);
  return b;
}

// 受けて、中身の長さと付帯データを並べる (pid はわかる名前で)
static const char *got(int s, int room) {
  static char b[512];
  char data[64];
  union { char c[512]; struct cmsghdr h; } u;
  struct iovec v = {data, sizeof data};
  struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = room ? u.c : NULL, .msg_controllen = room};
  int n = recvmsg(s, &m, MSG_DONTWAIT), at;
  if (n < 0) return strerror(errno);
  at = snprintf(b, sizeof b, "%d%s", n, m.msg_flags & MSG_CTRUNC ? " CTRUNC" : "");
  for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
    struct ucred k = {0};
    int fd;
    size_t l = c->cmsg_len - CMSG_LEN(0);
    memcpy(&k, CMSG_DATA(c), l < sizeof k ? l : sizeof k);
    memcpy(&fd, CMSG_DATA(c), sizeof fd);
    if (c->cmsg_type == SCM_CREDENTIALS || c->cmsg_type == CREDENTIALS_THREAD)
      at += snprintf(b + at, sizeof b - at, " %s=%s%s", c->cmsg_type == SCM_CREDENTIALS ? "cred" : "thread",
                     k.pid == getpid() ? "me" : k.pid == tid && tid ? "thread" : k.pid == 0 ? "0" : "?", (k.pid ? k.uid == getuid() && k.gid == getgid() : !k.uid && !k.gid) ? "" : " (not my uid)");
    else {
      at += snprintf(b + at, sizeof b - at, " %s", c->cmsg_type == SCM_RIGHTS ? "rights" : c->cmsg_type == 4 ? "pidfd" : "?");
      close(fd);
    }
  }
  return b;
}

static void *helper(void *p) {
  tid = syscall(SYS_gettid);
  if (send(*(int *)p, "th", 2, 0) != 2) perror("send");
  return NULL;
}

static void by_thread(int s) {
  pthread_t t;
  pthread_create(&t, NULL, helper, &s);
  pthread_join(t, NULL);
}

static void by_me(int s) {
  if (send(s, "me", 2, 0) != 2) perror("send");
}

int main(void) {
  setvbuf(stdout, NULL, _IONBF, 0);
  int d[2], s[2];
  socketpair(AF_UNIX, SOCK_DGRAM, 0, d);
  if (set(d[0], PASSCRED_THREAD, 0) == ENOPROTOOPT) return printf("credthread: this kernel has no SO_PASSCRED_THREAD\n"), 0;
  is("new", get(d[0]), "0 (4)");
  is("set 7", strerror(set(d[0], PASSCRED_THREAD, 7)), "Success");
  is("and read", get(d[0]), "1 (4)");
  for (int f = AF_INET; f; f = f == AF_INET ? AF_INET6 : f == AF_INET6 ? AF_NETLINK : 0) {
    int i = socket(f, f == AF_NETLINK ? SOCK_RAW : SOCK_DGRAM, 0);
    const char *n = f == AF_INET ? "inet" : f == AF_INET6 ? "inet6" : "netlink";
    is(n, strerror(set(i, PASSCRED_THREAD, 1)), strerror(EOPNOTSUPP));
    is(n, get(i), strerror(EOPNOTSUPP));
    close(i);
  }
  by_me(d[1]);
  is("dgram, by the leader", got(d[0], 512), "2 thread=me");
  by_thread(d[1]);
  is("dgram, by a thread", got(d[0], 512), "2 thread=thread");
  set(d[0], SO_PASSCRED, 1);
  by_thread(d[1]);
  is("with SO_PASSCRED", got(d[0], 512), "2 cred=me thread=thread");
  by_thread(d[1]);
  is("no room for the second", got(d[0], CMSG_SPACE(sizeof(struct ucred))), "2 CTRUNC cred=me");
  set(d[0], SO_PASSCRED, 0);
  by_thread(d[1]);
  is("no control buffer", got(d[0], 0), "2 CTRUNC");
  // 並び
  set(d[0], SO_PASSCRED, 1);
  set(d[0], PASSPIDFD, 1);
  char cb[CMSG_SPACE(sizeof(int))] = {0};
  struct iovec v = {"me", 2};
  struct msghdr m = {.msg_iov = &v, .msg_iovlen = 1, .msg_control = cb, .msg_controllen = sizeof cb};
  struct cmsghdr *c = CMSG_FIRSTHDR(&m);
  c->cmsg_level = SOL_SOCKET, c->cmsg_type = SCM_RIGHTS, c->cmsg_len = CMSG_LEN(sizeof(int));
  memcpy(CMSG_DATA(c), &(int){1}, sizeof(int));
  if (sendmsg(d[1], &m, 0) != 2) perror("sendmsg");
  is("the order", got(d[0], 512), "2 cred=me thread=me rights pidfd");
  // stream: つながるか
  for (int thr = 0; thr < 2; thr++) {
    socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    set(s[0], thr ? PASSCRED_THREAD : SO_PASSCRED, 1);
    by_me(s[1]);
    by_thread(s[1]);
    is(thr ? "stream, thread" : "stream", got(s[0], 512), thr ? "2 thread=me" : "4 cred=me");
    is("  then", got(s[0], 512), thr ? "2 thread=thread" : strerror(EAGAIN));
    close(s[0]);
    close(s[1]);
  }
  // accept したものは listen しているものから
  struct sockaddr_un a = {.sun_family = AF_UNIX};
  int l = socket(AF_UNIX, SOCK_STREAM, 0), k = socket(AF_UNIX, SOCK_STREAM, 0);
  snprintf(a.sun_path + 1, sizeof a.sun_path - 1, "credthread-%d", getpid());
  if (bind(l, (void *)&a, sizeof a) || listen(l, 1)) perror("bind");
  set(l, PASSCRED_THREAD, 1);
  if (connect(k, (void *)&a, sizeof a)) perror("connect");
  int n = accept(l, NULL, NULL);
  is("accepted", get(n), "1 (4)");
  by_thread(k);
  is("accepted: by a thread", got(n, 512), "2 thread=thread");
  close(k);
  is("at the end", got(n, 512), "0 thread=0");
  printf("credthread: %d failed\n", fails);
  return fails != 0;
}
