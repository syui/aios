// .. で始まるリンク (../f): どのファイルシステムでも、リンクのあるディレクトリの上から。引数の場所 (なければ /tmp と HOME) で
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#define CHECK(name, cond) do { if (!(cond)) { printf("FAIL %s: %s (errno %d)\n", where, name, errno); bad++; } } while (0)

static int bad;
static const char *where;

static void put(const char *path, const char *text) {
  int f = open(path, O_CREAT | O_TRUNC | O_WRONLY, 0644);
  if (write(f, text, strlen(text)) < 0) bad++;
  close(f);
}

// 中身が want か (want が NULL なら、ENOENT か)
static int is(const char *path, const char *want) {
  char b[20] = "";
  struct stat st;
  int f = open(path, O_RDONLY);
  if (!want) return f < 0 && errno == ENOENT && stat(path, &st) && errno == ENOENT;
  if (f < 0) return 0;
  int n = read(f, b, sizeof b - 1);
  close(f);
  return n >= 0 && !strcmp(b, want) && !stat(path, &st) && S_ISREG(st.st_mode);
}

static void links(const char *dir) {
  char old[4096], t[200];
  where = dir;
  snprintf(t, sizeof t, "%s/uplink-XXXXXX", dir);
  if (!getcwd(old, sizeof old) || !mkdtemp(t) || chdir(t)) {
    CHECK("a directory", 0);
    return;
  }
  mkdir("a", 0755), mkdir("a/b", 0755), mkdir("a/b/c", 0755);
  put("f", "top");
  put("a/f", "a");
  CHECK("links", !symlink("../f", "a/one") && !symlink("../../f", "a/b/two") && !symlink("./../f", "a/b/dot") && !symlink("..", "a/b/up") &&
                     !symlink("../b/../f", "a/b/mid") && !symlink("../no", "a/b/no") && !symlink("../one", "a/b/chain") && !symlink("../c", "a/b/c/self"));
  // 2 度ずつ (2 度めは覚えから)
  for (int i = 0; i < 2; i++) {
    CHECK("../f", is("a/one", "top"));
    CHECK("../../f", is("a/b/two", "top"));
    CHECK("./../f", is("a/b/dot", "a"));
    CHECK("..", is("a/b/up/f", "a"));
    CHECK("../b/../f", is("a/b/mid", "a"));
    CHECK("a link to a link", is("a/b/chain", "top"));
    CHECK("itself", is("a/b/c/self/self/../../f", "a") && is("a/b/c/self/self/../../../f", "top"));
    CHECK("nothing there", is("a/b/no", NULL));
    char abs[600];
    snprintf(abs, sizeof abs, "%s/a/b/two", t);
    CHECK("an absolute path", is(abs, "top"));
  }
  // できたら見え、変わったら変わったもの
  put("a/no", "now");
  CHECK("made later", is("a/b/no", "now"));
  CHECK("renamed", !rename("a/f", "a/g") && is("a/b/dot", NULL) && !rename("a/g", "a/f") && is("a/b/dot", "a"));
  // 上のディレクトリが動いたら、動いた先の上
  mkdir("z", 0755);
  put("z/f", "z");
  CHECK("moved", !rename("a/b", "z/b") && is("z/b/dot", "z") && is("z/b/two", "top") && is("a/b/dot", NULL));
  CHECK("moved back", !rename("z/b", "a/b") && is("a/b/dot", "a"));
  // いまのディレクトリから
  CHECK("from there", !chdir("a/b") && is("dot", "a") && is("two", "top") && is("up/f", "a") && !chdir("../.."));
  // 通れないディレクトリ (root は通れる)
  if (getuid()) {
    CHECK("closed", !chmod("a", 0) && open("a/b/dot", O_RDONLY) == -1 && errno == EACCES && !chmod("a", 0755) && is("a/b/dot", "a"));
  }
  if (system("rm -r a z f")) bad++;
  if (chdir(old) || rmdir(t)) bad++;
}

int main(int argc, char **argv) {
  if (argc > 1) {
    for (int i = 1; i < argc; i++) links(argv[i]);
  } else {
    links("/tmp");
    links(getenv("HOME") ? getenv("HOME") : ".");
  }
  printf(bad ? "uplink: %d FAILED\n" : "uplink: ok\n", bad);
  return bad != 0;
}
