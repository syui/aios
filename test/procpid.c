// /proc/self と /proc/self/task/TID のならび (名前、種類、許可) が Linux と同じか。手本の Linux (test/linux.config) に
// 合わせたもの: cgroup などはどちらにもない (io、wchan、schedstat、coredump_filter は 2026-11-22 から、timers と task の
// children は 2026-11-23 から両方に)。stack は
// aios にはあるが (0400)、手本は CONFIG_STACKTRACE がないのでないため見ない。中身は test/procfiles.c、procknobs.c、procmem.c、
// rlimit.c、procio.c
//
// ディレクトリのリンクの数と fd の大きさも: task は 2 + スレッドの数 (Chromium はこれで、スレッドが 1 つかをたしかめる)、fd の
// 大きさは開いている fd の数
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int cmp(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

static void list(const char *dir, const char *tag) {
  DIR *d = opendir(dir);
  if (!d) {
    printf("%s: %s\n", tag, strerror(errno));
    return;
  }
  char *names[256];
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < 256)
    if (strcmp(e->d_name, ".") && strcmp(e->d_name, "..") && strcmp(e->d_name, "stack"))
      names[n++] = strdup(e->d_name);
  closedir(d);
  qsort(names, n, sizeof(char *), cmp);
  printf("%s (%d):", tag, n);
  for (int i = 0; i < n; i++) {
    char p[512];
    snprintf(p, sizeof p, "%s/%s", dir, names[i]);
    struct stat st;
    if (lstat(p, &st) < 0)
      printf(" %s:%s", names[i], strerror(errno));
    else
      printf(" %s:%c%o", names[i], S_ISDIR(st.st_mode) ? 'd' : S_ISREG(st.st_mode) ? 'f' : S_ISLNK(st.st_mode) ? 'l' : '?', st.st_mode & 07777);
    free(names[i]);
  }
  printf("\n");
}

static void links(const char *tag) {
  static const char *const dirs[] = {"", "/task", "/fd", "/fdinfo", "/ns", "/attr", "/map_files"};
  printf("links %s:", tag);
  for (unsigned i = 0; i < sizeof dirs / sizeof *dirs; i++) {
    char p[64];
    snprintf(p, sizeof p, "/proc/self%s", dirs[i]);
    struct stat st;
    if (stat(p, &st) < 0)
      printf(" %s=%s", p, strerror(errno));
    else
      printf(" %s=%lu,%ld", *dirs[i] ? dirs[i] + 1 : "self", (unsigned long)st.st_nlink, (long)st.st_size);
  }
  printf("\n");
}

static pthread_barrier_t bar;

static void *wait_thread(void *arg) {
  pthread_barrier_wait(&bar);
  pthread_barrier_wait(&bar);
  return arg;
}

int main(void) {
  for (int fd = 3; fd < 64; fd++)
    close(fd);
  setvbuf(stdout, NULL, _IONBF, 0);
  list("/proc/self", "self");
  char t[64];
  snprintf(t, sizeof t, "/proc/self/task/%d", getpid());
  list(t, "task");
  struct stat st;
  lstat("/proc/net", &st);
  printf("/proc/net is a link %d, %ld long\n", S_ISLNK(st.st_mode), (long)st.st_size);
  links("1 thread");
  stat(t, &st);
  printf("task/TID: %lu links\n", (unsigned long)st.st_nlink);
  pthread_t th[3];
  pthread_barrier_init(&bar, NULL, 4);
  for (int i = 0; i < 3; i++)
    pthread_create(&th[i], NULL, wait_thread, NULL);
  pthread_barrier_wait(&bar);
  int fd = open("/dev/null", O_RDONLY);
  links("4 threads, 1 more fd");
  close(fd);
  pthread_barrier_wait(&bar);
  for (int i = 0; i < 3; i++)
    pthread_join(th[i], NULL);
  static const char *const tops[] = {"/proc/sys", "/proc/sys/kernel", "/proc/sysvipc"};
  for (int i = 0; i < 3; i++)
    printf("%s: %s\n", tops[i], stat(tops[i], &st) < 0 ? strerror(errno) : st.st_nlink == (i < 2 ? 1 : 2) ? "as many links as Linux" : "other");
  int np = 0;
  DIR *d = opendir("/proc");
  for (struct dirent *e; d && (e = readdir(d));)
    np += e->d_name[0] >= '0' && e->d_name[0] <= '9';
  stat("/proc", &st);
  printf("/proc: more links than processes %d\n", (int)st.st_nlink >= np + 2);
  return 0;
}
