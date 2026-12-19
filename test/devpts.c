// devpts (カーネル: devpts.rs。Linux の fs/devpts/inode.c): mount -t devpts ごとに別の疑似端末の組
//   自分の user と mount の namespace の中で 2 つつけて、番号、開けるか、名前、属性、断ることを見る。機械の端末が同じ番号でも
//   まざらないこと、閉じた端末の口を取っておいても (bind と O_PATH)、あとで同じ番号になった端末は開けないこと
//   答えは Linux 7.4-rc7 の fs/devpts/inode.c と drivers/tty/pty.c から。test/ldiff.sh devpts でくらべられる (root でない人で)
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>

static int bad; // CI (vm-ctests) のため: Linux とちがう答えがあれば 1
static const char *e(long r) { return r < 0 ? strerror(errno) : "ok"; }
static void is(const char *what, const char *got, const char *want) {
  printf("%s: %s\n", what, got);
  if (strcmp(got, want))
    printf("  want %s\n", want), bad = 1;
}
static void put(const char *f, const char *t) {
  int fd = open(f, O_WRONLY);
  if (fd < 0 || write(fd, t, strlen(t)) < 0)
    perror(f);
  close(fd);
}
static void names(const char *d, char *out) {
  int n[64] = {0}, ptmx = 0;
  DIR *p = opendir(d);
  for (struct dirent *i; p && (i = readdir(p));)
    if (!strcmp(i->d_name, "ptmx"))
      ptmx = 1;
    else if (i->d_name[0] != '.')
      n[atoi(i->d_name)] = 1;
  if (p)
    closedir(p);
  *out = 0;
  for (int i = 0; i < 64; i++)
    if (n[i])
      sprintf(out + strlen(out), "%d ", i);
  strcat(out, ptmx ? "ptmx" : "");
}
// 親を開いて、番号を返し、子を開けるように
static int ptmx(const char *path, int *num) {
  int m = open(path, O_RDWR | O_NOCTTY), z = 0;
  *num = -1;
  if (m >= 0)
    ioctl(m, TIOCGPTN, num), ioctl(m, TIOCSPTLCK, &z);
  return m;
}
static const char *talk(int m, int s) {
  static char b[32];
  memset(b, 0, sizeof b);
  struct termios t;
  tcgetattr(s, &t);
  cfmakeraw(&t);
  tcsetattr(s, TCSANOW, &t);
  if (write(m, "to the slave", 12) != 12 || read(s, b, 12) != 12 || strcmp(b, "to the slave"))
    return "no";
  memset(b, 0, sizeof b);
  return write(s, "back", 4) == 4 && read(m, b, 4) == 4 && !strcmp(b, "back") ? "ok" : "no";
}

int main(void) {
  char t[300], a[300];
  // 機械の端末を 1 つ (番号はなんでも)。中の組の 0 とまざらないかを見る
  int hn, hm = ptmx("/dev/ptmx", &hn);
  int host = open("/dev/pts", O_RDONLY | O_DIRECTORY);
  uid_t u = getuid();
  gid_t g = getgid();
  if (unshare(CLONE_NEWUSER | CLONE_NEWNS)) {
    perror("unshare");
    return 2;
  }
  put("/proc/self/setgroups", "deny");
  snprintf(t, sizeof t, "0 %d 1\n", u);
  put("/proc/self/uid_map", t);
  snprintf(t, sizeof t, "0 %d 1\n", g);
  put("/proc/self/gid_map", t);
  mount(0, "/", 0, MS_REC | MS_PRIVATE, 0);
  mkdir("/tmp/devpts", 0700);
  if (mount("t", "/tmp/devpts", "tmpfs", 0, 0) || chdir("/tmp/devpts")) {
    perror("tmpfs");
    return 2;
  }
  mkdir("a", 0755), mkdir("b", 0755), mkdir("c", 0755);
  is("mount a", e(mount("devpts", "a", "devpts", MS_NOSUID | MS_NOEXEC, "newinstance,ptmxmode=0666,mode=0620")), "ok");
  is("mount b", e(mount("devpts", "b", "devpts", 0, "ptmxmode=666,max=2")), "ok");
  is("an unknown option", e(mount("devpts", "c", "devpts", 0, "nothere=1")), "Invalid argument");
  is("a gid not in the namespace", e(mount("devpts", "c", "devpts", 0, "gid=5")), "Invalid argument");
  is("max 0", e(mount("devpts", "c", "devpts", 0, "max=0")), "Invalid argument");
  is("empty", (names("a", t), t), "ptmx");

  struct stat st, sf;
  stat("a/ptmx", &st);
  snprintf(t, sizeof t, "%o %d:%d ino %d uid %d", st.st_mode, major(st.st_rdev), minor(st.st_rdev), (int)st.st_ino, st.st_uid);
  is("ptmx", t, "20666 5:2 ino 2 uid 0");
  stat("a", &st);
  snprintf(t, sizeof t, "%o ino %d uid %d nlink %d", st.st_mode, (int)st.st_ino, st.st_uid, (int)st.st_nlink);
  is("a", t, "40755 ino 1 uid 65534 nlink 2");
  struct statfs fs;
  statfs("a", &fs);
  snprintf(t, sizeof t, "%lx", (long)fs.f_type);
  is("magic", t, "1cd1");

  int n0, n1, nb, m0 = ptmx("a/ptmx", &n0), m1 = ptmx("a/ptmx", &n1), mb = ptmx("b/ptmx", &nb);
  snprintf(t, sizeof t, "%d %d %d", n0, n1, nb);
  is("numbers", t, "0 1 0");
  is("a has", (names("a", t), t), "0 1 ptmx");
  is("b has", (names("b", t), t), "0 ptmx");
  stat("a/1", &st);
  snprintf(t, sizeof t, "%o %d:%d ino %d uid %d", st.st_mode, major(st.st_rdev), minor(st.st_rdev), (int)st.st_ino, st.st_uid);
  is("a/1", t, "20620 136:1 ino 4 uid 0");
  stat("b/0", &st);
  snprintf(t, sizeof t, "%o", st.st_mode);
  is("b/0", t, "20600");
  int s0 = open("a/0", O_RDWR | O_NOCTTY), sb = open("b/0", O_RDWR | O_NOCTTY);
  is("a/0 talks", talk(m0, s0), "ok");
  is("b/0 talks", talk(mb, sb), "ok");
  is("the machine's own is quiet", poll(&(struct pollfd){hm, POLLIN, 0}, 1, 0) ? "no" : "ok", "ok");
  stat("a/0", &st), fstat(s0, &sf);
  is("fstat is the same file", st.st_ino == sf.st_ino && st.st_dev == sf.st_dev && st.st_rdev == sf.st_rdev ? "ok" : "no", "ok");
  stat("b/0", &st);
  is("a/0 and b/0 differ", st.st_dev != sf.st_dev ? "ok" : "no", "ok");
  int n2, m2 = ptmx("b/ptmx", &n2), n3, m3 = ptmx("b/ptmx", &n3);
  is("max", m2 >= 0 && m3 < 0 ? strerror(errno) : "no", "No space left on device");

  // 断ること
  is("rename", e(rename("a/0", "a/5")), "Permission denied");
  is("link", e(link("a/0", "a/5")), "Permission denied");
  is("unlink", e(unlink("a/0")), "Permission denied");
  is("create", e(open("a/new", O_CREAT | O_WRONLY, 0600)), "Permission denied");
  is("mkdir", e(mkdir("a/new", 0700)), "Permission denied");
  is("a/01", e(open("a/01", O_RDWR | O_NOCTTY)), "No such file or directory");
  is("chmod", e(chmod("a/1", 0640)), "ok");
  stat("a/1", &st);
  snprintf(t, sizeof t, "%o", st.st_mode);
  is("a/1 after chmod", t, "20640");

  // 閉じた端末の口を取っておく: 同じ番号の新しい端末は開けない
  close(open("keep", O_CREAT | O_WRONLY, 0600));
  is("bind a/1", e(mount("a/1", "keep", 0, MS_BIND, 0)), "ok");
  int path = open("a/1", O_PATH);
  close(m1);
  is("a after a close", (names("a", t), t), "0 ptmx");
  m1 = ptmx("a/ptmx", &n1);
  snprintf(t, sizeof t, "%d", n1);
  is("the number again", t, "1");
  is("the old bind", e(open("keep", O_RDWR | O_NOCTTY)), strerror(EIO));
  snprintf(a, sizeof a, "/proc/self/fd/%d", path);
  is("the old O_PATH", e(open(a, O_RDWR | O_NOCTTY)), strerror(EIO));
  is("the new one", e(open("a/1", O_RDWR | O_NOCTTY)), "ok");

  // 制御端末に: /dev/tty と、うしろのハングアップ
  fflush(stdout);
  pid_t p = fork();
  if (!p) {
    close(m1);
    setsid();
    int s = open("a/1", O_RDWR);
    int c = open("/dev/tty", O_RDWR);
    _exit(s < 0 ? 1 : c < 0 ? 2 : tcgetpgrp(s) != getpid() ? 3 : (write(c, "x", 1), pause(), 4));
  }
  char x = 0;
  int got = poll(&(struct pollfd){m1, POLLIN, 0}, 1, 3000) > 0 && read(m1, &x, 1) == 1;
  is("a controlling terminal", got && x == 'x' ? "ok" : "no", "ok");
  close(m1);
  int w = 0;
  for (int i = 0; i < 300 && waitpid(p, &w, WNOHANG) == 0; i++)
    usleep(10000);
  is("it hangs up", WIFSIGNALED(w) ? strsignal(WTERMSIG(w)) : "no", "Hangup");
  // /dev/ptmx は、となりの pts にマウントした組のものに。外せば機械のものにもどる
  int hn2, m4 = -1;
  if (mount("devpts", "/dev/pts", "devpts", 0, "")) {
    perror("/dev/pts");
    return 2;
  }
  m4 = ptmx("/dev/ptmx", &hn2);
  snprintf(t, sizeof t, "%d", hn2);
  is("/dev/ptmx makes one in /dev/pts", t, "0");
  is("/dev/pts has", (names("/dev/pts", t), t), "0 ptmx");
  // 機械の端末を、その /dev/pts が見えないところで閉じても、口は残らない
  snprintf(t, sizeof t, "%d", hn);
  is("the machine's own is there", e(fstatat(host, t, &st, 0)), "ok");
  close(hm);
  is("and gone when closed", e(fstatat(host, t, &st, 0)), "No such file or directory");
  int s4 = open("/dev/pts/0", O_RDWR | O_NOCTTY);
  is("it talks", talk(m4, s4), "ok");
  // /dev/pts に別のディレクトリをかぶせて /dev/ptmx を開いても、そこのファイルはさわられない (Linux は ENODEV)
  mkdir("d", 0755);
  for (int i = 0; i < 256; i++)
    snprintf(t, sizeof t, "d/%d", i), close(open(t, O_CREAT | O_WRONLY, 0600));
  mount("d", "/dev/pts", 0, MS_BIND, 0);
  close(open("/dev/ptmx", O_RDWR | O_NOCTTY));
  int files = 0;
  for (int i = 0; i < 256; i++)
    snprintf(t, sizeof t, "d/%d", i), files += !stat(t, &st) && S_ISREG(st.st_mode);
  snprintf(t, sizeof t, "%d", files);
  is("files under /dev/pts", t, "256");
  // 外した組の端末は、開いているうちは動く
  is("unmount", e(umount2("b", MNT_DETACH)), "ok");
  is("still talks", talk(mb, sb), "ok");
  return bad;
}
