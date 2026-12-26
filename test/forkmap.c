// fork と、共有で写しているファイルの fsync / 穴あけ / 切りつめが、同時のとき。fork は、ページ表の写しを大きなロックの外で先に作る。
// 写しおえてから、fsync が書いたページを書きこみ禁止にもどしても (次の書きで、また印がつくように)、穴あけがページを外しても、
// 子の表にも届くか:
//   sync    fork も fsync も終わってから子が書いたら、更新時刻が進む (進まなければ、書いた印がつかず、ディスクに行かない)
//   punch   fork も穴あけも終わったら、子にも 0 が見える
//   cut     fork も切りつめも終わったら、子が触れば SIGBUS
//   forkmap DIR [回]   DIR は ext4 (tmpfs の写しは、fork した子が触ったときに写すので、この道を通らない)
#define _GNU_SOURCE
#include <fcntl.h>
#include <linux/falloc.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { PAGES = 64, SIZE = PAGES * 4096 };

static struct shared {
    atomic_int turn, done, go;
} *s;
static int fd;
static char *m;

static long long mtime(void) {
    struct stat st;
    fstat(fd, &st);
    return st.st_mtim.tv_sec * 1000000000LL + st.st_mtim.tv_nsec;
}

static void bus(int sig) {
    (void)sig;
    _exit(7);
}

// 相手: turn が進むたびに 1 度する
static void other(int what) {
    prctl(PR_SET_PDEATHSIG, SIGKILL);
    for (int k = 1;; k++) {
        while (atomic_load(&s->turn) < k) {}
        for (volatile int i = 0; i < k % 64 * 200; i++) {}
        if (what == 0) fsync(fd);
        else if (what == 1) fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 0, SIZE);
        else if (ftruncate(fd, 0)) {}
        atomic_store(&s->done, k);
    }
}

static int race(int what, int rounds) {
    static const char *name[] = {"sync", "punch", "cut"};
    int bad = 0;
    s->turn = s->done = 0;
    pid_t o = fork();
    if (!o) other(what);
    for (int k = 1; k <= rounds; k++) {
        if (ftruncate(fd, SIZE)) return 1;
        for (int i = 0; i < PAGES; i++) m[i * 4096] = 'x';
        s->go = 0;
        atomic_store(&s->turn, k);
        pid_t c = fork();
        if (!c) {
            signal(SIGBUS, bus);
            while (!atomic_load(&s->go)) usleep(100);
            if (what == 0) {
                m[(PAGES - 1) * 4096] = 'y';
                _exit(0);
            }
            int n = 0;
            for (int i = 0; i < PAGES; i++) n += m[i * 4096] == 'x';
            _exit(n > 0);
        }
        while (atomic_load(&s->done) < k) usleep(10);
        long long t = mtime();
        if (what == 0) usleep(12000);
        atomic_store(&s->go, 1);
        int st;
        waitpid(c, &st, 0);
        bad += what == 0 ? mtime() == t : what == 1 ? st != 0 : !WIFEXITED(st) || WEXITSTATUS(st) != 7;
    }
    kill(o, SIGKILL);
    waitpid(o, NULL, 0);
    static const char *why[] = {"a write of the child left no mark", "the child still saw the old bytes", "the child could still touch the page"};
    if (bad) printf("  FAIL %s: %s, %d times of %d\n", name[what], why[what], bad, rounds);
    return bad != 0;
}

int main(int argc, char **argv) {
    if (argc < 2 || chdir(argv[1])) return perror("DIR"), 1;
    int n = argc > 2 ? atoi(argv[2]) : 200, bad = 0;
    s = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    fd = open("forkmap.tmp", O_RDWR | O_CREAT | O_TRUNC, 0600);
    unlink("forkmap.tmp");
    m = mmap(0, SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (fd < 0 || m == MAP_FAILED || s == MAP_FAILED) return perror("map"), 1;
    bad += race(0, n);
    bad += race(1, n * 5);
    bad += race(2, n * 5);
    printf("forkmap: %d failed\n", bad);
    return bad != 0;
}
