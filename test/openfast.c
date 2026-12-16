// 棚にないファイルの大きなロックなしの open (カーネルの fastdir::fast_open: statc の表で名前を引き、ext4 の名前と inode
// から新しく開く。書く口も) があっても、Linux と同じ答えになるか: aios の中で動かす
// (aarch64-linux-gnu-gcc -O2 -static -o openfast test/openfast.c)。どれも 2 回ずつ (1 回目で表に入り、2 回目は
// ロックなしの道):
//   link      リンクのディレクトリを通って開いたものの /proc/self/fd は、たどった先のパス
//   perm      (root でなければ) 0000 は読めない、0444 は書けない、0200 は書けるが読めない、通れないディレクトリの下も
//   txtbsy    動かしているプログラムは書く口で開けない (ETXTBSY)。止まれば開ける
//   replace   rename で置きかえたら新しい中身、消したら ENOENT
//   dirfd     開いたディレクトリからの fstatat と openat。ディレクトリの名前を変えて、前の名前に別のディレクトリを
//             作っても、開いたほうのもの
//   fresh     書いたあと (inode の版が進んだあと) の stat は、いまの大きさと時刻 (fstat と同じ)
//   lookup    はじめて引く名前 (表にない): ないものは ENOENT、あるものは fstat と同じ。通れないディレクトリの下は
//             EACCES。マウント先 (/tmp、/dev、/run、/proc、/sys) は、かぶせたものの根 (下の ext4 のディレクトリではない)
//   opendir   O_DIRECTORY で開いたディレクトリ (3 回: 2 回目からはロックなしの道) の fstat、getdents、fchdir と getcwd、
//             /proc/self/fd。ふつうのファイルは ENOTDIR、書く口は EISDIR、読めないディレクトリは EACCES (root でなければ)、
//             消したら ENOENT
// openfast DIR
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
static int fails;
static void expect(const char *what, int got, int want) {
  if (got != want) { printf("FAIL %s: got %d (%s) want %d\n", what, got, got < 0 ? strerror(-got) : "", want); fails++; }
  else printf("ok   %s\n", what);
}
static int op(const char *p, int flags) { int fd = open(p, flags); if (fd < 0) return -errno; close(fd); return 0; }
int main(int argc, char **argv) {
  if (argc > 1 && !strcmp(argv[1], "--wait")) { char c; while (read(0, &c, 1) > 0) {} return 0; }
  char d[PATH_MAX - 64];
  snprintf(d, sizeof d, "%s/openfast.%d", argv[1], (int)getpid());
  mkdir(d, 0755);
  if (chdir(d) < 0 || !getcwd(d, sizeof d)) return 1;
  // 1. リンクのディレクトリを通ったファイルの /proc/self/fd は、たどった先のパス
  mkdir("d", 0755);
  close(open("d/f", O_CREAT | O_WRONLY, 0644));
  if (symlink("d", "l") < 0) perror("symlink");
  char want[PATH_MAX], got[PATH_MAX], fdp[64];
  snprintf(want, sizeof want, "%s/d/f", d);
  for (int k = 0; k < 3; k++) {
    struct stat st;
    stat("l/f", &st);
    int fd = open("l/f", O_RDONLY);
    snprintf(fdp, sizeof fdp, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(fdp, got, sizeof got - 1);
    got[n > 0 ? n : 0] = 0;
    close(fd);
    printf("%s fd path via link (%d): %s\n", strcmp(got, want) ? "FAIL" : "ok  ", k, got);
    if (strcmp(got, want)) fails++;
    fd = open("d/f", O_RDONLY);
    n = readlink(fdp, got, sizeof got - 1);
    got[n > 0 ? n : 0] = 0;
    close(fd);
    printf("%s fd path plain (%d): %s\n", strcmp(got, want) ? "FAIL" : "ok  ", k, got);
    if (strcmp(got, want)) fails++;
  }
  // 2. 許し (root でなければ): 0000 は読めない、0444 は書けない、0200 は書けるが読めない
  if (geteuid() != 0) {
    close(open("p", O_CREAT | O_WRONLY, 0644));
    for (int k = 0; k < 2; k++) expect("read 0644", op("p", O_RDONLY), 0);
    chmod("p", 0);
    for (int k = 0; k < 2; k++) expect("read 0000", op("p", O_RDONLY), -EACCES);
    chmod("p", 0444);
    for (int k = 0; k < 2; k++) expect("read 0444", op("p", O_RDONLY), 0);
    for (int k = 0; k < 2; k++) expect("write 0444", op("p", O_WRONLY), -EACCES);
    for (int k = 0; k < 2; k++) expect("rdwr 0444", op("p", O_RDWR), -EACCES);
    chmod("p", 0200);
    for (int k = 0; k < 2; k++) expect("write 0200", op("p", O_WRONLY), 0);
    for (int k = 0; k < 2; k++) expect("read 0200", op("p", O_RDONLY), -EACCES);
    chmod("p", 0644);
    // 通れないディレクトリの下
    mkdir("nx", 0755);
    close(open("nx/f", O_CREAT | O_WRONLY, 0644));
    for (int k = 0; k < 2; k++) expect("read under 0755", op("nx/f", O_RDONLY), 0);
    chmod("nx", 0644);
    for (int k = 0; k < 2; k++) expect("read under 0644 dir", op("nx/f", O_RDONLY), -EACCES);
    for (int k = 0; k < 2; k++) expect("write under 0644 dir", op("nx/f", O_WRONLY), -EACCES);
    chmod("nx", 0755);
  } else printf("skip permission checks (root)\n");
  // 3. 動かしているプログラムは書く口で開けない (ETXTBSY)。止まれば開ける
  {
    int in = open("/proc/self/exe", O_RDONLY), out = open("tb", O_CREAT | O_WRONLY | O_TRUNC, 0755);
    char buf[65536];
    ssize_t n;
    while ((n = read(in, buf, sizeof buf)) > 0) if (write(out, buf, n) != n) break;
    close(in); close(out);
    for (int k = 0; k < 2; k++) expect("write tb (not running)", op("tb", O_WRONLY), 0);
    int pipefd[2];
    if (pipe(pipefd) < 0) return 1;
    pid_t c = fork();
    if (c == 0) { close(pipefd[1]); dup2(pipefd[0], 0); execl("./tb", "tb", "--wait", (char *)0); _exit(127); }
    usleep(300000);
    for (int k = 0; k < 2; k++) expect("write tb (running)", op("tb", O_WRONLY), -ETXTBSY);
    for (int k = 0; k < 2; k++) expect("rdwr tb (running)", op("tb", O_RDWR), -ETXTBSY);
    for (int k = 0; k < 2; k++) expect("read tb (running)", op("tb", O_RDONLY), 0);
    close(pipefd[0]); close(pipefd[1]);
    waitpid(c, 0, 0);
    for (int k = 0; k < 2; k++) expect("write tb (stopped)", op("tb", O_WRONLY), 0);
  }
  // 4. 消したもの、置きかえたもの
  {
    int fd = open("r", O_CREAT | O_WRONLY, 0644); if (write(fd, "old", 3) != 3) {} close(fd);
    for (int k = 0; k < 2; k++) expect("open r", op("r", O_RDONLY), 0);
    fd = open("r2", O_CREAT | O_WRONLY, 0644); if (write(fd, "new", 3) != 3) {} close(fd);
    rename("r2", "r");
    char b[8] = {0};
    fd = open("r", O_RDONLY); if (read(fd, b, 3) != 3) {} close(fd);
    printf("%s after rename-over: %s\n", strcmp(b, "new") ? "FAIL" : "ok  ", b);
    if (strcmp(b, "new")) fails++;
    unlink("r");
    for (int k = 0; k < 2; k++) expect("open unlinked", op("r", O_RDONLY), -ENOENT);
    for (int k = 0; k < 2; k++) expect("write unlinked", op("r", O_WRONLY), -ENOENT);
  }
  // 5. 開いたディレクトリから (fstatat と openat)
  {
    mkdir("D", 0755);
    int fd = open("D/f", O_CREAT | O_WRONLY, 0644); if (write(fd, "D", 1) != 1) {} close(fd);
    struct stat a, b;
    stat("D/f", &a);
    int dfd = open("D", O_RDONLY | O_DIRECTORY);
    for (int k = 0; k < 2; k++) {
      int r = fstatat(dfd, "f", &b, 0);
      printf("%s fstatat dirfd (%d)\n", r == 0 && b.st_ino == a.st_ino ? "ok  " : "FAIL", k);
      if (r != 0 || b.st_ino != a.st_ino) fails++;
    }
    for (int k = 0; k < 2; k++) expect("fstatat dirfd missing", fstatat(dfd, "nope", &b, 0) < 0 ? -errno : 0, -ENOENT);
    // 名前を変えて、前の名前に別のディレクトリと f を作る: dirfd は前のもの (E) をさしたまま
    rename("D", "E");
    mkdir("D", 0755);
    fd = open("D/f", O_CREAT | O_WRONLY, 0644); if (write(fd, "new", 3) != 3) {} close(fd);
    struct stat c;
    stat("D/f", &c);
    for (int k = 0; k < 2; k++) {
      int r = fstatat(dfd, "f", &b, 0);
      printf("%s fstatat dirfd after rename (%d)\n", r == 0 && b.st_ino == a.st_ino && b.st_ino != c.st_ino ? "ok  " : "FAIL", k);
      if (r != 0 || b.st_ino != a.st_ino || b.st_ino == c.st_ino) fails++;
      char got1[4] = {0};
      int ofd = openat(dfd, "f", O_RDONLY);
      if (ofd < 0 || read(ofd, got1, 3) != 1 || got1[0] != 'D') { printf("FAIL openat dirfd after rename (%d): '%s'\n", k, got1); fails++; }
      else printf("ok   openat dirfd after rename (%d)\n", k);
      if (ofd >= 0) close(ofd);
    }
    close(dfd);
  }
  // 6. 書いたあとの stat (inode の版が進んだあと) は、いまの大きさ
  {
    int fd = open("w", O_CREAT | O_WRONLY, 0644);
    close(fd);
    struct stat a, b;
    for (int k = 0; k < 3; k++) {
      stat("w", &a);
      fd = open("w", O_WRONLY | O_APPEND);
      if (write(fd, "0123456789", 10) != 10) {}
      fstat(fd, &b);
      close(fd);
      stat("w", &a);
      int ok = a.st_size == 10 * (k + 1) && a.st_size == b.st_size && a.st_mtim.tv_sec == b.st_mtim.tv_sec && a.st_mtim.tv_nsec == b.st_mtim.tv_nsec && a.st_blocks == b.st_blocks;
      printf("%s stat after write (%d): size %lld\n", ok ? "ok  " : "FAIL", k, (long long)a.st_size);
      if (!ok) fails++;
      int dfd = open(".", O_RDONLY | O_DIRECTORY);
      struct stat c;
      fstatat(dfd, "w", &c, 0);
      close(dfd);
      if (c.st_size != b.st_size) { printf("FAIL fstatat after write (%d): size %lld\n", k, (long long)c.st_size); fails++; }
    }
  }
  // 7. はじめて引く名前
  {
    struct stat a, b;
    for (int k = 0; k < 2; k++) expect("stat new missing", stat("never", &a) < 0 ? -errno : 0, -ENOENT);
    int fd = open("seen", O_CREAT | O_WRONLY, 0640);
    fstat(fd, &b);
    close(fd);
    for (int k = 0; k < 2; k++) {
      int r = stat("seen", &a);
      printf("%s stat new name (%d)\n", r == 0 && a.st_ino == b.st_ino && a.st_mode == b.st_mode ? "ok  " : "FAIL", k);
      if (r != 0 || a.st_ino != b.st_ino || a.st_mode != b.st_mode) fails++;
    }
    for (int k = 0; k < 2; k++) expect("lstat new missing", lstat("never2", &a) < 0 ? -errno : 0, -ENOENT);
    if (symlink("seen", "ln") == 0) {
      for (int k = 0; k < 2; k++) {
        int r = stat("ln", &a);
        printf("%s stat through link (%d)\n", r == 0 && a.st_ino == b.st_ino ? "ok  " : "FAIL", k);
        if (r != 0 || a.st_ino != b.st_ino) fails++;
        r = lstat("ln", &a);
        printf("%s lstat link (%d)\n", r == 0 && S_ISLNK(a.st_mode) ? "ok  " : "FAIL", k);
        if (r != 0 || !S_ISLNK(a.st_mode)) fails++;
      }
    }
    if (geteuid() != 0) {
      mkdir("nx2", 0755);
      close(open("nx2/f", O_CREAT | O_WRONLY, 0644));
      chmod("nx2", 0644);
      for (int k = 0; k < 2; k++) expect("stat under 0644 dir", stat("nx2/g", &a) < 0 ? -errno : 0, -EACCES);
      for (int k = 0; k < 2; k++) expect("stat file under 0644 dir", stat("nx2/f", &a) < 0 ? -errno : 0, -EACCES);
      chmod("nx2", 0755);
      for (int k = 0; k < 2; k++) expect("stat under 0755 dir again", stat("nx2/f", &a) < 0 ? -errno : 0, 0);
    }
    const char *mp[] = {"/tmp", "/dev", "/run", "/proc", "/sys"};
    for (int i = 0; i < 5; i++) {
      int dfd = open(mp[i], O_RDONLY | O_DIRECTORY);
      if (dfd < 0) continue;
      fstat(dfd, &b);
      close(dfd);
      for (int k = 0; k < 2; k++) {
        int r = stat(mp[i], &a);
        printf("%s stat %s (%d)\n", r == 0 && a.st_ino == b.st_ino && a.st_dev == b.st_dev ? "ok  " : "FAIL", mp[i], k);
        if (r != 0 || a.st_ino != b.st_ino || a.st_dev != b.st_dev) fails++;
      }
    }
  }
  // opendir: O_DIRECTORY で開く
  {
    mkdir("od", 0755);
    close(open("od/a", O_CREAT | O_WRONLY, 0644));
    close(open("od/b", O_CREAT | O_WRONLY, 0644));
    struct stat a, b;
    stat("od", &a);
    char od[PATH_MAX];
    snprintf(od, sizeof od, "%s/od", d);
    for (int k = 0; k < 3; k++) {
      int fd = open("od", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
      if (fd < 0) { printf("FAIL opendir (%d): %s\n", k, strerror(errno)); fails++; continue; }
      int ok = fstat(fd, &b) == 0 && b.st_ino == a.st_ino && S_ISDIR(b.st_mode);
      // 中の名前: . .. a b
      char buf[4096];
      int n = 0, seen = 0;
      long r;
      while ((r = syscall(SYS_getdents64, fd, buf, sizeof buf)) > 0)
        for (long o = 0; o < r;) {
          unsigned short reclen = *(unsigned short *)(buf + o + 16);
          const char *name = buf + o + 19;
          n++;
          if (!strcmp(name, "a")) seen |= 1;
          if (!strcmp(name, "b")) seen |= 2;
          o += reclen;
        }
      ok = ok && n == 4 && seen == 3;
      snprintf(fdp, sizeof fdp, "/proc/self/fd/%d", fd);
      ssize_t l = readlink(fdp, got, sizeof got - 1);
      got[l > 0 ? l : 0] = 0;
      ok = ok && !strcmp(got, od);
      char cwd[PATH_MAX];
      ok = ok && fchdir(fd) == 0 && getcwd(cwd, sizeof cwd) && !strcmp(cwd, od) && chdir(d) == 0;
      close(fd);
      printf("%s opendir (%d): %d names, fd path %s\n", ok ? "ok  " : "FAIL", k, n, got);
      if (!ok) fails++;
    }
    for (int k = 0; k < 2; k++) expect("O_DIRECTORY on a file", op("od/a", O_RDONLY | O_DIRECTORY), -ENOTDIR);
    for (int k = 0; k < 2; k++) expect("O_DIRECTORY for writing", op("od", O_WRONLY | O_DIRECTORY), -EISDIR);
    if (geteuid() != 0) {
      chmod("od", 0311);
      for (int k = 0; k < 2; k++) expect("opendir without read", op("od", O_RDONLY | O_DIRECTORY), -EACCES);
      chmod("od", 0755);
      for (int k = 0; k < 2; k++) expect("opendir with read again", op("od", O_RDONLY | O_DIRECTORY), 0);
    }
    unlink("od/a");
    unlink("od/b");
    rmdir("od");
    for (int k = 0; k < 2; k++) expect("opendir after rmdir", op("od", O_RDONLY | O_DIRECTORY), -ENOENT);
  }
  printf("openfast: %s (%d failed)\n", fails ? "BAD" : "ok", fails);
  return fails != 0;
}
