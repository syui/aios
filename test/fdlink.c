// /proc/self/fd/N を、開いたものの種類ごとにたどる: stat (リンクの先)、readlink、開きなおし。絶対の名前と、/proc と
// /proc/self/fd の口からの相対の名前で。Chromium は自分の fd をぜんぶ stat して、ディレクトリを開いていないかをたしかめる
// (1 つでも ENOENT なら落ちる)。名前を変えたあとの行き先は、まだちがうので見ない (doc/todo.json の fd-rename)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <unistd.h>

// 毎回ちがうところ: inode の番号は N に、作ったファイルのディレクトリと名前は FILE に、pid は PID に
static void tidy(char *l) {
  char *num = strchr(l, '['), *name = strrchr(l, '/');
  if (num && num[1] >= '0' && num[1] <= '9')
    strcpy(num, "[N]");
  if (name && (!strncmp(name, "/fdlink", 7) || name[1] == '#')) {
    strcpy(l, strstr(name, " (deleted)") ? "FILE (deleted)" : "FILE");
  }
  if (!strncmp(l, "/proc/", 6) && name)
    memmove(l + 9, name, strlen(name) + 1), memcpy(l + 6, "PID", 3);
}

static void show(const char *what, int fd) {
  if (fd < 0) {
    printf("%-22s cannot open: %s\n", what, strerror(errno));
    return;
  }
  char p[64], l[512];
  snprintf(p, sizeof p, "/proc/self/fd/%d", fd); // 番号は p + 14
  struct stat st, fs;
  int r = stat(p, &st), e = errno;
  fstat(fd, &fs);
  ssize_t n = readlink(p, l, sizeof l - 1);
  l[n < 0 ? 0 : n] = 0;
  tidy(l);
  printf("%-22s stat ", what);
  if (r < 0)
    printf("%s", strerror(e));
  else
    printf("mode %o links %d same %d", st.st_mode, S_ISDIR(st.st_mode) ? !!st.st_nlink : (int)st.st_nlink, st.st_dev == fs.st_dev && st.st_ino == fs.st_ino && st.st_mode == fs.st_mode);
  int again = open(p, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
  printf(", link %s, open again %s", l, again < 0 ? strerror(errno) : "ok");
  if (again >= 0)
    close(again);
  // /proc の口から self/fd を開き、その中の番号で (Chromium の ProcUtil::HasOpenDirectory)
  int proc = open("/proc", O_RDONLY | O_DIRECTORY), dir = openat(proc, "self/fd/", O_RDONLY | O_DIRECTORY);
  struct stat rs;
  struct statx sx;
  r = fstatat(dir, p + 14, &rs, 0);
  printf(", from the directory %s", r < 0 ? strerror(errno) : rs.st_ino == fs.st_ino ? "same" : "other");
  r = statx(dir, p + 14, 0, STATX_BASIC_STATS, &sx);
  printf(" %s", r < 0 ? strerror(errno) : sx.stx_ino == fs.st_ino ? "same" : "other");
  again = openat(dir, p + 14, O_RDONLY | O_NONBLOCK);
  printf(" %s\n", again < 0 ? strerror(errno) : "ok");
  if (again >= 0)
    close(again);
  close(dir);
  close(proc);
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  if (chdir(argc > 1 ? argv[1] : "/tmp") < 0)
    return 1;
  int p[2], s[2];
  (void)!pipe(p);
  show("pipe read", p[0]);
  show("pipe write", p[1]);
  socketpair(AF_UNIX, SOCK_STREAM, 0, s);
  show("unix stream", s[0]);
  socketpair(AF_UNIX, SOCK_SEQPACKET, 0, s);
  show("unix seqpacket", s[0]);
  show("unix dgram", socket(AF_UNIX, SOCK_DGRAM, 0));
  show("tcp", socket(AF_INET, SOCK_STREAM, 0));
  show("udp", socket(AF_INET, SOCK_DGRAM, 0));
  show("netlink", socket(AF_NETLINK, SOCK_RAW, 0));
  show("eventfd", eventfd(0, 0));
  show("epoll", epoll_create1(0));
  show("timerfd", timerfd_create(CLOCK_MONOTONIC, 0));
  sigset_t m;
  sigemptyset(&m);
  show("signalfd", signalfd(-1, &m, 0));
  show("inotify", inotify_init1(0));
  show("memfd", memfd_create("a b", MFD_CLOEXEC));
  show("pidfd", syscall(SYS_pidfd_open, getpid(), 0));
  show("/dev/null", open("/dev/null", O_RDWR));
  show("/dev/urandom", open("/dev/urandom", O_RDONLY));
  show("directory", open("/etc", O_RDONLY | O_DIRECTORY));
  show("O_PATH", open("/usr", O_PATH));
  show("proc file", open("/proc/self/status", O_RDONLY));
  show("ns", open("/proc/self/ns/uts", O_RDONLY));
  char f[] = "fdlinkXXXXXX", d[] = "fdlinkdXXXXXX";
  int fd = mkstemp(f);
  fchmod(fd, 0600);
  unlink(f);
  show("deleted file", fd);
  (void)!mkdtemp(d);
  fd = open(d, O_RDONLY | O_DIRECTORY);
  rmdir(d);
  show("deleted directory", fd);
  show("O_TMPFILE", open(".", O_TMPFILE | O_RDWR, 0600));
  int shm = shm_open("/fdlink", O_CREAT | O_RDWR, 0600);
  shm_unlink("/fdlink");
  show("deleted /dev/shm", shm);
  // 大きさのちがう読むだけの口 (Chromium の ReadOnlySharedMemoryRegion: memfd か shm を /proc/self/fd で開きなおす)
  char ro[64];
  snprintf(ro, sizeof ro, "/proc/self/fd/%d", shm);
  show("its read-only fd", open(ro, O_RDONLY));
  return 0;
}
