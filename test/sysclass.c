// /sys の class の装置 (ディスク、ネット、NVMe、入力) がどこにあるか: /sys/block、/sys/class/{block,net,nvme,input}、/sys/dev/block の
// リンクの先と、たどった先のディレクトリの中 (名前、mode、リンクの先。deep でなければ中身は読まない: 数が変わる stat など)。
// 引数 deep なら、たどった先のファイルの中身も。virtio の装置の下の block/、net/、input/ (test/virtio.c ではたどらない
// ところ)。入力の装置 (inputN) は capabilities/、id/、eventN/ の中も。NVMe の diag/ の中も。/sys/dev/char の入力 (13:N) の
// リンクも。
// aios は test/ldiff.sh --root sysclass、Linux は test/linux-vm.sh rootexec に LINUX_QEMU_ARGS で同じ装置を
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int deep;

static int cmp(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

static int names(const char *dir, char **out, int max) {
  DIR *d = opendir(dir);
  if (!d)
    return -1;
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < max)
    if (strcmp(e->d_name, ".") && strcmp(e->d_name, ".."))
      out[n++] = strdup(e->d_name);
  closedir(d);
  qsort(out, n, sizeof(char *), cmp);
  return n;
}

static void content(const char *p, int ind) {
  int fd = open(p, O_RDONLY);
  if (fd < 0) {
    printf("%*s  = %s\n", ind, "", strerror(errno));
    return;
  }
  char b[512];
  ssize_t n = read(fd, b, sizeof b - 1);
  int err = errno;
  close(fd);
  if (n < 0) {
    printf("%*s  = %s\n", ind, "", strerror(err));
    return;
  }
  printf("%*s  = \"", ind, "");
  for (ssize_t i = 0; i < n; i++)
    if (b[i] == '\n')
      printf("\\n");
    else if (b[i] >= 0x20 && b[i] < 0x7f)
      putchar(b[i]);
    else
      printf("\\x%02x", (unsigned char)b[i]);
  printf("\"\n");
}

static void list(const char *dir, int ind);

// 入力の装置 (inputN) の中で、たどるディレクトリ (capabilities、id と eventN)
static int sub(const char *name) { return !strcmp(name, "capabilities") || !strcmp(name, "id") || !strncmp(name, "event", 5); }

// ディレクトリの中を 1 段だけ (ディレクトリは名前だけ。入力の装置の中の sub は中も)
static void list(const char *dir, int ind) {
  char *n[256];
  int k = names(dir, n, 256);
  if (k < 0) {
    printf("%*s%s: %s\n", ind, "", dir, strerror(errno));
    return;
  }
  for (int i = 0; i < k; i++) {
    char p[PATH_MAX];
    snprintf(p, sizeof p, "%s/%s", dir, n[i]);
    struct stat st;
    if (lstat(p, &st) < 0) {
      printf("%*s%s: %s\n", ind, "", n[i], strerror(errno));
    } else if (S_ISLNK(st.st_mode)) {
      char t[PATH_MAX] = {0};
      readlink(p, t, sizeof t - 1);
      printf("%*s%s -> %s\n", ind, "", n[i], t);
    } else if (S_ISDIR(st.st_mode)) {
      printf("%*s%s/ %o\n", ind, "", n[i], st.st_mode & 07777);
      if ((strstr(dir, "/input/input") && sub(n[i])) || (strstr(dir, "/nvme/") && !strcmp(n[i], "diag")))
        list(p, ind + 2);
    } else {
      printf("%*s%s %o\n", ind, "", n[i], st.st_mode & 07777);
      if (deep && (st.st_mode & 0444) && strcmp(n[i], "stat") && strcmp(n[i], "inflight"))
        content(p, ind);
    }
    free(n[i]);
  }
}

// dir の中のリンクごとに、その先 (follow なら、たどった先の場所と中も)
static void links(const char *dir, int follow) {
  char *n[256];
  int k = names(dir, n, 256);
  printf("%s:%s\n", dir, k < 0 ? " (none)" : "");
  for (int i = 0; i < k; i++) {
    char p[PATH_MAX], t[PATH_MAX] = {0}, real[PATH_MAX];
    snprintf(p, sizeof p, "%s/%s", dir, n[i]);
    struct stat st;
    lstat(p, &st);
    if (S_ISLNK(st.st_mode)) {
      readlink(p, t, sizeof t - 1);
      printf("%s -> %s\n", n[i], t);
    } else {
      printf("%s (not a link: %s)\n", n[i], S_ISDIR(st.st_mode) ? "directory" : "file");
    }
    if (follow && realpath(p, real)) {
      printf(" at %s\n", real);
      list(real, 2);
    }
    free(n[i]);
  }
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  deep = argc > 1 && !strcmp(argv[1], "deep");
  links("/sys/block", 1);
  links("/sys/class/block", 0);
  links("/sys/dev/block", 0);
  links("/sys/class/net", 1);
  links("/sys/class/nvme", 1);
  links("/sys/class/input", 1);
  // 入力の eventN の文字デバイス (13:64 から)
  // /sys/dev/char には端末などもたくさんある
  static char *n[4096];
  int k = names("/sys/dev/char", n, 4096);
  printf("/sys/dev/char (13:N):\n");
  for (int i = 0; i < k; i++) {
    if (!strncmp(n[i], "13:", 3)) {
      char p[PATH_MAX], t[PATH_MAX] = {0};
      snprintf(p, sizeof p, "/sys/dev/char/%s", n[i]);
      readlink(p, t, sizeof t - 1);
      printf("%s -> %s\n", n[i], t);
    }
    free(n[i]);
  }
  return 0;
}
