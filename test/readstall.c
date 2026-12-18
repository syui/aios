// おそいディスクへの書き出しのあいだ、読みと、作る・消す・名前を変えるがどれだけ待つか、待つあいだ CPU を回していないか。
// aios の中で動かす (zig cc -target aarch64-linux-musl -O2 -static -o readstall test/readstall.c)。Linux でも動く。
//   前の aios は、USB のディスクで書き出しと読みを来た順に出したので、読みは書き出しのあとにまわり、眠って読んだものも、
//   そのあいだにだれかが書けば捨てていた。パスをたどる・作る・消すあいだの読みは、大きなロックを持ったまま回って待った
//   (USB メモリから動かす機械が、書き出しのあいだ重かった)。速さは、bin/run.sh のディスクを USB に、おそくして見る:
//   AIOS_DISK_BUS=usb AIOS_DISK_OPTS=throttling.bps-write=5000000 AIOS_CMDLINE=root=/dev/sda2 (test/vm.py にも効く)
//   readstall [-w MB] [-k NAME] [DIR]   DIR (既定はいまのところ) の readstall.d に 1600 このファイルと 48 MiB のものを作り、
//   キャッシュを捨てて (sudo と /proc/sys/vm/drop_caches) から、下のものを 1 つずつ。-w MB は、うしろで MB の大きさの
//   ファイルを書きなおしつづける (既定は 0: なし)。-k は NAME だけ。1 行に 1 つ: かかった時間、そのあいだの自分の sys、
//   別のスレッドの、大きなロックのいるシステムコール (/proc/self/stat を読む) の 1 回のいちばん長いもの
#define _GNU_SOURCE
#include <dirent.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define N 40
#define FILES 1600
#define BIG 48

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static double sys_ms(void) {
  struct rusage r;
  getrusage(RUSAGE_THREAD, &r);
  return r.ru_stime.tv_sec * 1e3 + r.ru_stime.tv_usec / 1e3;
}

static volatile double worst;
static volatile int stop;

static void *beat(void *a) {
  char buf[512];
  while (!stop) {
    double t = now();
    int f = open("/proc/self/stat", O_RDONLY);
    if (f >= 0) {
      if (read(f, buf, sizeof buf) < 0) perror("/proc/self/stat");
      close(f);
    }
    t = now() - t;
    if (t > worst) worst = t;
    usleep(1000);
  }
  return a;
}

static char *nm(const char *p, int i) {
  static char b[2][64];
  static int k;
  k = !k;
  snprintf(b[k], sizeof b[k], "d/%s%d", p, i);
  return b[k];
}

static void touch(const char *p, int flags) {
  int f = open(p, O_CREAT | O_WRONLY | flags, 0644);
  if (f < 0 || write(f, p, 5) != 5) perror(p);
  close(f);
}

static void t_stat(void) {
  struct stat s;
  for (int i = 0; i < N; i++)
    if (stat(nm("f", i * 37), &s)) perror("stat");
}

static void t_read(void) {
  char buf[4096];
  for (int i = 0; i < N; i++) {
    int f = open(nm("f", i * 37 + 1), O_RDONLY);
    if (f < 0 || read(f, buf, sizeof buf) < 0) perror("read");
    close(f);
  }
}

static void t_readdir(void) {
  DIR *d = opendir("d");
  int n = 0;
  while (d && readdir(d)) n++;
  if (n < FILES) printf("readdir: only %d names\n", n);
  if (d) closedir(d);
}

static void t_create(void) {
  for (int i = 0; i < N * 10; i++) touch(nm("n", i), O_EXCL);
}

static void t_mkdir(void) {
  for (int i = 0; i < N; i++)
    if (mkdir(nm("D", i), 0755)) perror("mkdir");
}

static void t_rename(void) {
  for (int i = 0; i < N; i++)
    if (rename(nm("f", i * 37 + 2), nm("r", i))) perror("rename");
}

static void t_unlink(void) {
  for (int i = 0; i < N; i++)
    if (unlink(nm("f", i * 37 + 3))) perror("unlink");
}

static void t_chmod(void) {
  for (int i = 0; i < N; i++)
    if (chmod(nm("f", i * 37 + 4), 0600)) perror("chmod");
}

static void t_patch(void) {
  int f = open("big", O_WRONLY);
  for (int i = 0; i < N; i++)
    if (pwrite(f, "hello", 5, i * 1000003L) != 5) perror("pwrite");
  close(f);
}

static void t_bigread(void) {
  char buf[4096];
  int f = open("big", O_RDONLY);
  for (int i = 0; i < N; i++)
    if (pread(f, buf, sizeof buf, 20000000 + i * 500009L) < 0) perror("pread");
  close(f);
}

// 自分の写しを 3 つ (どれもキャッシュにない実行ファイル)
static void t_exec(void) {
  for (int i = 0; i < 3; i++) {
    pid_t p = fork();
    if (!p) {
      execl(nm("x", i), "readstall", "-0", NULL);
      _exit(127);
    }
    int st;
    waitpid(p, &st, 0);
    if (st) printf("exec: status %x\n", st);
  }
}

static const struct {
  const char *name;
  void (*f)(void);
} T[] = {{"stat", t_stat}, {"read", t_read}, {"readdir", t_readdir}, {"create", t_create}, {"mkdir", t_mkdir}, {"rename", t_rename}, {"unlink", t_unlink}, {"chmod", t_chmod}, {"patch", t_patch}, {"bigread", t_bigread}, {"exec", t_exec}};

static void copy_self(const char *to) {
  static char buf[1 << 16];
  int a = open("/proc/self/exe", O_RDONLY), b = open(to, O_CREAT | O_WRONLY, 0755);
  ssize_t n;
  while ((n = read(a, buf, sizeof buf)) > 0)
    if (write(b, buf, n) != n) perror(to);
  close(a);
  close(b);
}

int main(int argc, char **argv) {
  long mb = 0;
  const char *only = NULL;
  int o;
  while ((o = getopt(argc, argv, "0w:k:")) > 0) {
    if (o == '0') return 0;
    else if (o == 'w') mb = atol(optarg);
    else if (o == 'k') only = optarg;
    else return 2;
  }
  setvbuf(stdout, NULL, _IONBF, 0);
  if (optind < argc && chdir(argv[optind])) return perror(argv[optind]), 2;
  if (mkdir("readstall.d", 0755) || chdir("readstall.d") || mkdir("d", 0755)) return perror("readstall.d"), 2;
  char *m = calloc(1, 1 << 20);
  for (int i = 0; i < FILES; i++) touch(nm("f", i), 0);
  for (int i = 0; i < 3; i++) copy_self(nm("x", i));
  int f = open("big", O_CREAT | O_WRONLY, 0644);
  for (int i = 0; i < BIG; i++)
    if (write(f, m, 1 << 20) < 0) perror("big");
  close(f);
  sync();
  pthread_t th;
  pthread_create(&th, NULL, beat, NULL);
  pid_t w = 0;
  if (mb) {
    w = fork();
    if (!w) {
      int f = open("w", O_CREAT | O_WRONLY, 0644);
      for (long i = 0;; i++) {
        if (i % mb == 0) lseek(f, 0, SEEK_SET);
        m[0] = i;
        if (write(f, m, 1 << 20) < 0) _exit(1);
      }
    }
    sleep(4);
  }
  double wall = 0, cpu = 0;
  for (size_t i = 0; i < sizeof T / sizeof *T; i++) {
    if (only && strcmp(only, T[i].name)) continue;
    if (system("echo 3 | sudo -n tee /proc/sys/vm/drop_caches > /dev/null")) printf("readstall: cannot drop the caches\n");
    worst = 0;
    double t = now(), s = sys_ms();
    T[i].f();
    t = now() - t, s = sys_ms() - s;
    wall += t, cpu += s;
    printf("%-8s %8.0f ms  sys %6.0f ms  others stopped %5.0f ms\n", T[i].name, t, s, worst);
  }
  printf("%-8s %8.0f ms  sys %6.0f ms\n", "all", wall, cpu);
  if (w) {
    kill(w, SIGKILL);
    waitpid(w, NULL, 0);
  }
  stop = 1;
  pthread_join(th, NULL);
  return chdir("..") || system("rm -rf readstall.d") ? 1 : 0;
}
