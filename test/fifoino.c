// 名前つきのパイプ (FIFO) の fd が、そのファイルシステムの inode を指すか (引数のディレクトリで: tmpfs と ext4)。
// Linux の FIFO の file の inode は ext4 や tmpfs のもの (pipefs ではない) なので、fstat / fstatfs / statx は名前の
// stat と同じ、fchmod / fchown / futimens はその inode を変え、/proc/self/fd/N はパス、fdinfo の ino も同じ。書くと
// mtime と ctime が (fifo_pipe_write の file_update_time)、読むと atime が (fifo_pipe_read の file_accessed) 変わる。
// user.* の xattr はふつうのファイルとディレクトリだけ (書くのは EPERM、読むのは ENODATA)。inotify には開いた・
// 書いた・読んだ・閉じた・属性が出る。ftruncate は EINVAL、fallocate と lseek は ESPIPE、fsync は EINVAL、mmap は
// ENODEV、F_SETLEASE は EINVAL。
// /proc/self/fd/N を開きなおすと同じパイプ。消したあとの nlink は 0、/proc/self/fd/N は " (deleted)" つき
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>

static int e(long r) { return r < 0 ? -errno : (int)r; }

static const char *dir;

static char d[512];

// パスのはじめの作ったディレクトリを D に (Linux は /work、aios はホームの下で、pid がつく)
static void saypath(const char *what, const char *p) {
  size_t n = strlen(d);
  if (strncmp(p, d, n) == 0)
    printf("%s D%s\n", what, p + n);
  else
    printf("%s %s\n", what, p);
}

static void link_of(const char *what, int fd) {
  char lp[64], b[1024];
  snprintf(lp, sizeof lp, "/proc/self/fd/%d", fd);
  ssize_t n = readlink(lp, b, sizeof b - 1);
  if (n < 0) {
    printf("%s readlink %d\n", what, -errno);
    return;
  }
  b[n] = 0;
  saypath(what, b);
}

static void events(int in) {
  char b[4096];
  ssize_t n = read(in, b, sizeof b);
  printf("inotify");
  if (n < 0)
    printf(" %d", -errno);
  static const struct {
    unsigned m;
    const char *s;
  } names[] = {{IN_ACCESS, "ACCESS"}, {IN_MODIFY, "MODIFY"}, {IN_ATTRIB, "ATTRIB"}, {IN_CLOSE_WRITE, "CLOSE_WRITE"},
                {IN_CLOSE_NOWRITE, "CLOSE_NOWRITE"}, {IN_OPEN, "OPEN"}, {IN_DELETE_SELF, "DELETE_SELF"}, {IN_IGNORED, "IGNORED"}};
  for (ssize_t i = 0; i < n;) {
    struct inotify_event *ev = (struct inotify_event *)(b + i);
    printf(" ");
    int first = 1;
    for (unsigned k = 0; k < sizeof names / sizeof names[0]; k++)
      if (ev->mask & names[k].m) {
        printf("%s%s", first ? "" : "|", names[k].s);
        first = 0;
      }
    i += sizeof *ev + ev->len;
  }
  printf("\n");
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  dir = argc > 1 ? argv[1] : "/tmp";
  umask(022);
  char f[600];
  snprintf(d, sizeof d, "%s/fifoino.%d", dir, getpid());
  if (mkdir(d, 0755))
    return 1;
  snprintf(f, sizeof f, "%s/f", d);
  printf("mkfifo %d\n", e(mkfifo(f, 0644)));

  int in = inotify_init1(IN_NONBLOCK);
  printf("watch %d\n", e(inotify_add_watch(in, f, IN_ALL_EVENTS)) > 0);

  struct stat st, fs;
  int fd = open(f, O_RDWR | O_NONBLOCK);
  printf("open %d\n", fd >= 0);
  events(in);
  stat(f, &st);
  fstat(fd, &fs);
  printf("fstat mode %o nlink %ju same dev %d same ino %d uid %d gid %d size %jd blksize ok %d\n", fs.st_mode,
         (uintmax_t)fs.st_nlink, fs.st_dev == st.st_dev, fs.st_ino == st.st_ino, fs.st_uid == getuid(), fs.st_gid == getgid(),
         (intmax_t)fs.st_size, fs.st_blksize > 0);
  struct stat es;
  printf("fstatat empty %d same ino %d\n", e(fstatat(fd, "", &es, AT_EMPTY_PATH)), es.st_ino == st.st_ino);
  struct statx sx, px;
  printf("statx %d same ino %d same mnt %d\n", e(statx(fd, "", AT_EMPTY_PATH, STATX_BASIC_STATS | STATX_MNT_ID, &sx)), sx.stx_ino == st.st_ino,
         statx(AT_FDCWD, f, 0, STATX_MNT_ID, &px) == 0 && px.stx_mnt_id == sx.stx_mnt_id);
  struct statfs a, b;
  statfs(d, &a);
  printf("fstatfs %d same type %d\n", e(fstatfs(fd, &b)), a.f_type == b.f_type);
  link_of("link", fd);
  {
    char p[64], buf[512];
    snprintf(p, sizeof p, "/proc/self/fdinfo/%d", fd);
    FILE *fp = fopen(p, "r");
    unsigned long long ino = 0;
    while (fp && fgets(buf, sizeof buf, fp))
      sscanf(buf, "ino: %llu", &ino);
    if (fp)
      fclose(fp);
    printf("fdinfo ino same %d\n", ino == st.st_ino);
  }

  // 属性: fd で変えると名前の stat に見える
  printf("fchmod %d", e(fchmod(fd, 0600)));
  stat(f, &st);
  printf(" mode %o\n", st.st_mode);
  events(in);
  printf("fchown %d\n", e(fchown(fd, -1, getgid())));
  events(in);
  // 時刻はいまから前に (手本の Linux の VM は時計が 1970 からはじまる)。atime を mtime より前にして、relatime でも
  // 読めば変わるように
  time_t now = time(NULL), ta = now - 5000, tm = now - 4000;
  struct timespec ts[2] = {{ta, 0}, {tm, 0}};
  printf("futimens %d", e(futimens(fd, ts)));
  stat(f, &st);
  printf(" atime %d mtime %d\n", st.st_atime == ta, st.st_mtime == tm);
  events(in);

  // 書くと mtime と ctime、読むと atime
  time_t c0 = st.st_ctime;
  printf("write %d", e(write(fd, "abc", 3)));
  stat(f, &st);
  printf(" mtime moved %d ctime moved %d\n", st.st_mtime >= now, st.st_ctime >= c0);
  events(in);
  char r[8];
  printf("read %d", e(read(fd, r, sizeof r)));
  stat(f, &st);
  printf(" atime moved %d\n", st.st_atime >= now);
  events(in);

  // xattr: user.* はふつうのファイルとディレクトリだけ
  char v[64];
  printf("fsetxattr user %d fgetxattr user %d flistxattr %d\n", e(fsetxattr(fd, "user.x", "1", 1, 0)),
         e(fgetxattr(fd, "user.x", v, sizeof v)), e(flistxattr(fd, v, sizeof v)));

  // 中身のないファイルとして
  printf("ftruncate %d fallocate %d lseek %d fsync %d fdatasync %d syncfs %d\n", e(ftruncate(fd, 0)), e(fallocate(fd, 0, 0, 10)),
         e(lseek(fd, 0, SEEK_CUR)), e(fsync(fd)), e(fdatasync(fd)), e(syncfs(fd)));
  void *m = mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, 0);
  printf("mmap %d\n", m == MAP_FAILED ? -errno : 0);
  printf("setlease %d getlease %d flock %d\n", e(fcntl(fd, F_SETLEASE, F_RDLCK)), e(fcntl(fd, F_GETLEASE)), e(flock(fd, LOCK_EX | LOCK_NB)));
  printf("fchdir %d openat %d\n", e(fchdir(fd)), e(openat(fd, "x", O_RDONLY)));
  events(in);

  // /proc/self/fd/N を開きなおすと同じパイプ
  {
    char lp[64];
    snprintf(lp, sizeof lp, "/proc/self/fd/%d", fd);
    int fd2 = open(lp, O_RDONLY | O_NONBLOCK);
    printf("reopen %d", fd2 >= 0);
    write(fd, "xy", 2);
    printf(" read %d\n", e(read(fd2, r, sizeof r)));
    events(in);
    close(fd2);
    events(in);
  }

  // 消しても開いたまま
  printf("unlink %d", e(unlink(f)));
  fstat(fd, &fs);
  printf(" nlink %ju\n", (uintmax_t)fs.st_nlink);
  link_of("link", fd);
  events(in);
  close(fd);
  events(in);

  // ふつうのファイルも同じ: 開いたまま消すと IN_ATTRIB、DELETE_SELF は最後に閉じたとき
  {
    char g[600];
    snprintf(g, sizeof g, "%s/g", d);
    int gfd = open(g, O_CREAT | O_RDWR, 0644);
    inotify_add_watch(in, g, IN_ALL_EVENTS);
    printf("reg unlink %d\n", e(unlink(g)));
    link_of("reg link", gfd);
    events(in);
    close(gfd);
    events(in);
  }
  rmdir(d);
  return 0;
}
