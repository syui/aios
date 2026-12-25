// いっぱいの ext4 で、しくじった操作がほかのデータをなくさないか (Linux と同じ答え)。引数は ext4 のディレクトリ (root で。空きを
// みな fallocate で埋めるので、ほかの人がいないところで):
//   - 未初期化の extent のとびとびへの書きこみ (extent の木が分かれるのに新しいブロックが要る) が ENOSPC になっても、前に書けた
//     ものと、書けなかったところ (0) はそのまま
//   - とびとびの穴あけ (PUNCH_HOLE) が ENOSPC になっても、のこりはそのまま
//   - 長い名前のファイルとディレクトリを、入らなくなるまで作る。作れたものはみな引けて (索引の木の葉が分かれるときも)、
//     しくじったものは inode ものこさない (statfs の f_ffree)。親のリンクの数は 2 + ディレクトリの数
//   - リンクは 65000 まで (EMLINK)
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/statvfs.h>
#include <unistd.h>

static int bad;
#define CHECK(x, ...) do { if (!(x)) { bad++; printf("FAIL %d: ", __LINE__); printf(__VA_ARGS__); printf(" (errno %d)\n", errno); fflush(stdout); } } while (0)

#define BS 4096
#define N 3000

static void pat(char *b, int f, long k) {
  for (int i = 0; i < BS / 8; i++) ((unsigned long *)b)[i] = (f + 1) * 0x9e3779b97f4a7c15ul ^ (k * 1024 + i);
}

static int is_pat(const char *b, int f, long k) {
  char w[BS];
  pat(w, f, k);
  return !memcmp(b, w, BS);
}

static int zeros(const char *b) {
  for (int i = 0; i < BS; i++)
    if (b[i]) return 0;
  return 1;
}

// 空きをみな取る (はじめは大きく、だんだん小さく)
static void fill(int fd) {
  off_t at = lseek(fd, 0, SEEK_END);
  for (off_t n = 256 << 20; n >= BS; n /= 2)
    while (!fallocate(fd, 0, at, n)) at += n;
}

static unsigned long long nfree(const char *dir) {
  struct statfs s;
  statfs(dir, &s);
  return s.f_ffree;
}

int main(int c, char **v) {
  if (c < 2 || chdir(v[1])) return printf("usage: fsfull DIR\n"), 2;
  struct statfs s;
  statfs(".", &s);
  if (s.f_type != 0xEF53) return printf("ok (not ext4)\n"), 0;
  mkdir("fsfull.d", 0755);
  if (chdir("fsfull.d")) return perror("chdir"), 2;
  char b[BS];
  static char ok[N], hole[N];
  int u = open("unwritten", O_RDWR | O_CREAT | O_TRUNC, 0600), w = open("written", O_RDWR | O_CREAT | O_TRUNC, 0600), f = open("fill", O_RDWR | O_CREAT | O_TRUNC, 0600);
  CHECK(u >= 0 && w >= 0 && f >= 0, "open");
  CHECK(!fallocate(u, 0, 0, (off_t)N * BS), "fallocate");
  for (long k = 0; k < N; k++) {
    pat(b, 1, k);
    CHECK(pwrite(w, b, BS, k * BS) == BS, "pwrite %ld", k);
  }
  // 名前: いっぱいになる前に、索引つきのディレクトリを作っておく
  mkdir("names", 0755);
  int d = open("names", O_RDONLY | O_DIRECTORY);
  char name[256];
  long files = 0, dirs = 0;
#define NAME(k) (memset(name, 'x', 200), sprintf(name + 200 - (k) % 60, "-%06ld", (long)(k)), name)
  for (; files < 100; files++) CHECK(!mknodat(d, NAME(files), S_IFREG | 0600, 0), "mknod %ld", files);
  fsync(u);
  fsync(w);
  fill(f);
  long wrote = 0, punched = 0, refused = 0;
  for (long k = 1; k < N; k += 2) {
    pat(b, 0, k);
    ssize_t r = pwrite(u, b, BS, k * BS);
    CHECK(r == BS || (r < 0 && errno == ENOSPC), "pwrite to an unwritten block: %zd", r);
    ok[k] = r == BS;
    wrote += r == BS;
    refused += r < 0;
  }
  for (long k = 1; k < N; k += 2) {
    int r = fallocate(w, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, k * BS, BS);
    CHECK(!r || errno == ENOSPC, "punch");
    hole[k] = !r;
    punched += !r;
    refused += r < 0;
    fill(f); // あいたブロックもすぐに
  }
  // いっぱいのところで名前を足す
  unsigned long long before = nfree(".");
  long made = files, fails = 0;
  int kind[4000];
  memset(kind, 0, sizeof kind);
  for (long k = files; k < 4000 && fails < 200; k++) {
    int r = k % 4 == 3 ? mkdirat(d, NAME(k), 0755) : mknodat(d, NAME(k), S_IFREG | 0600, 0);
    CHECK(!r || errno == ENOSPC, "create %ld", k);
    kind[k] = r ? 0 : k % 4 == 3 ? 2 : 1;
    dirs += kind[k] == 2;
    made += !r;
    fails += r < 0;
    // 1 度しくじったら、3 つずつブロックをあける (葉を分けるところと、索引や中身のとちゅうで、いろいろにしくじるように)
    if (r && fails % 4 == 0) {
      struct stat st;
      fstat(f, &st);
      CHECK(!ftruncate(f, st.st_size - (fails / 4 % 5 + 1) * BS), "ftruncate");
    }
  }
  CHECK(fails > 0, "never full");
  CHECK(before - nfree(".") == (unsigned long long)(made - files), "%lld inodes for %ld names", before - nfree("."), made - files);
  struct stat st;
  fstat(d, &st);
  CHECK(st.st_nlink == 2 + dirs, "nlink %ld, %ld directories", (long)st.st_nlink, dirs);
  CHECK(!ftruncate(f, 0), "ftruncate");
  fsync(f);
  posix_fadvise(u, 0, 0, POSIX_FADV_DONTNEED);
  posix_fadvise(w, 0, 0, POSIX_FADV_DONTNEED);
  long lost = 0;
  for (long k = 0; k < N; k++) {
    CHECK(pread(u, b, BS, k * BS) == BS, "pread");
    if (!(ok[k] ? is_pat(b, 0, k) : zeros(b)) && lost++ < 5) CHECK(0, "block %ld of the unwritten file (written %d)", k, ok[k]);
    CHECK(pread(w, b, BS, k * BS) == BS, "pread");
    if (!(hole[k] ? zeros(b) : is_pat(b, 1, k)) && lost++ < 5) CHECK(0, "block %ld of the written file (punched %d)", k, hole[k]);
  }
  CHECK(!lost, "%ld blocks lost", lost);
  lost = 0;
  for (long k = 0; k < 4000; k++) {
    int want = k < files ? 1 : kind[k], r = fstatat(d, NAME(k), &st, AT_SYMLINK_NOFOLLOW);
    int is = r ? 0 : S_ISDIR(st.st_mode) ? 2 : 1;
    if (is != want && lost++ < 5) CHECK(0, "name %ld: %d, made as %d", k, is, want);
  }
  CHECK(!lost, "%ld names lost", lost);
  long seen = 0;
  DIR *dp = fdopendir(dup(d));
  for (struct dirent *e; (e = readdir(dp));) seen += e->d_name[0] == 'x';
  closedir(dp);
  CHECK(seen == made, "%ld names, %ld made", seen, made);
  for (long k = 0; k < 4000; k++) {
    int want = k < files ? 1 : kind[k];
    if (want) CHECK(!unlinkat(d, NAME(k), want == 2 ? AT_REMOVEDIR : 0), "unlink %ld", k);
  }
  CHECK(!unlinkat(AT_FDCWD, "names", AT_REMOVEDIR), "rmdir names");
  close(d);
  // リンクの数
  mkdir("links", 0755);
  d = open("links", O_RDONLY | O_DIRECTORY);
  close(openat(d, "0", O_CREAT | O_WRONLY, 0600));
  long n = 1;
  for (; n < 65010; n++) {
    sprintf(name, "%ld", n);
    if (linkat(d, "0", d, name, 0)) break;
  }
  CHECK(n == 65000 && errno == EMLINK, "%ld links", n);
  for (long k = 0; k < n; k++) {
    sprintf(name, "%ld", k);
    CHECK(!unlinkat(d, name, 0), "unlink");
  }
  rmdir("links");
  unlink("unwritten");
  unlink("written");
  unlink("fill");
  if (!chdir("..")) rmdir("fsfull.d");
  printf("%s %ld written, %ld punched, %ld refused; %ld names, %ld refused\n", bad ? "FAIL" : "ok", wrote, punched, refused, made, fails);
  return bad != 0;
}
