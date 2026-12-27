// 大きなページ (2 MiB。vm/huge.rs) を、スワップへ出したり入れたり、分けたり、まとめたり、fork したりしながら、中身がこわれないか。
//   hugeswap DIR SECS PROCS MB SWAP_MB    DIR に SWAP_MB のスワップを作り、PROCS こが MB ずつを SECS 秒 (root で。Linux でも 0 failed)
// メモリより多く (たとえば -m 768M の VM で 3 240 700) すると、回収が大きなページを分けて出すところも
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/swap.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#define H (2ul << 20)
#define PG 4096ul
#define N (H / PG)
typedef uint64_t u64;
static char *m;
static size_t W;       // 窓の数
static uint32_t *ver;  // 窓ごとの版 (0 は 0 のページ)

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}
static u64 val(size_t w, size_t i, uint32_t v, int k) { return v ? ((w * 1000003 + i) * 0x9e3779b97f4a7c15ull ^ (u64)v << 20 ^ k) | 1 : 0; }
static void put(size_t w, uint32_t v) {
    for (size_t i = 0; i < N; i++) {
        u64 *p = (u64 *)(m + w * H + i * PG);
        p[0] = val(w, i, v, 0), p[255] = val(w, i, v, 1), p[511] = val(w, i, v, 2);
    }
}
static int wrong(size_t w, uint32_t v, const char *who) {
    int b = 0;
    for (size_t i = 0; i < N; i++) {
        u64 *p = (u64 *)(m + w * H + i * PG);
        if (p[0] == val(w, i, v, 0) && p[255] == val(w, i, v, 1) && p[511] == val(w, i, v, 2)) continue;
        if (!b++) printf("  FAIL %s: window %zu page %zu version %u: %lx\n", who, w, i, v, (long)p[0]);
    }
    return b;
}
static long vm(const char *k) {
    FILE *f = fopen("/proc/vmstat", "r");
    char s[128];
    long v = -1;
    while (f && fgets(s, 128, f))
        if (!strncmp(s, k, strlen(k)) && s[strlen(k)] == ' ') v = atol(s + strlen(k));
    if (f) fclose(f);
    return v;
}

static int worker(int id, double end) {
    unsigned s = id * 7919 + 1; int bad = 0; long n = 0, failed = 0, col = 0;
    m = mmap(0, (W + 1) * H, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    m = (char *)(((uintptr_t)m + H - 1) & ~(H - 1));
    ver = calloc(W, 4);
    if (id & 1) madvise(m, W * H, MADV_HUGEPAGE);
    for (; now() < end && !bad; n++) {
        size_t w = rand_r(&s) % W;
        switch (rand_r(&s) % 11) {
        case 0: case 1: case 2: put(w, ++ver[w]); break;
        case 3: case 4: bad += wrong(w, ver[w], "read"); break;
        case 5: col += !madvise(m + w * H, H, 25); break;
        case 6: if (madvise(m + w * H + (rand_r(&s) % 2 ? 100 * PG : 0), H / 2, MADV_PAGEOUT)) failed++; break;
        case 7: madvise(m + w * H, H, MADV_DONTNEED), ver[w] = 0; break;
        case 8: mprotect(m + w * H + 30 * PG, 50 * PG, PROT_READ), bad += wrong(w, ver[w], "mprotect"), mprotect(m + w * H + 30 * PG, 50 * PG, PROT_READ | PROT_WRITE); break;
        case 9: {
            // 親が書いても、子には fork のときのもの。子が書いても、親には見えない
            int p[2], st, b = 0;
            char c;
            if (pipe(p)) break;
            pid_t k = fork();
            if (k < 0) {
                failed++, close(p[0]), close(p[1]);
                break;
            }
            if (!k) {
                close(p[1]);
                read(p[0], &c, 1);
                for (int i = 0; i < 6; i++) {
                    size_t x = i ? rand_r(&s) % W : w;
                    b += wrong(x, ver[x], "child");
                    if (i & 1) put(x, 99), b += wrong(x, 99, "child after its write"), put(x, ver[x]);
                }
                _exit(b != 0);
            }
            put(w, ++ver[w]);
            write(p[1], "", 1), close(p[0]), close(p[1]);
            if (rand_r(&s) & 1) bad += wrong(w, ver[w], "parent");
            waitpid(k, &st, 0);
            if (st) bad++, printf("  FAIL child status %x\n", st);
            break;
        }
        case 10: {
            size_t x = rand_r(&s) % W;
            if (x == w || !ver[x]) break;
            memcpy(m + w * H, m + x * H, H);
            bad += memcmp(m + w * H, m + x * H, H) != 0;
            put(w, ++ver[w]);
        }
        }
    }
    for (size_t w = 0; w < W && !bad; w++) bad += wrong(w, ver[w], "end");
    printf("#! worker %d: %ld steps, %ld collapsed, %ld failed calls, %d bad\n", id, n, col, failed, bad);
    fflush(stdout);
    return bad != 0;
}
int main(int c, char **v) {
    double secs = atof(v[2]); int P = atoi(v[3]), st, bad = 0; W = atoi(v[4]) / 2; long sw = atol(v[5]);
    char f[300]; snprintf(f, 300, "%s/hugeswap.swp", v[1]);
    static char b[1 << 20]; int fd = open(f, O_RDWR | O_CREAT | O_TRUNC, 0600);
    for (long i = 0; i < sw; i++) if (write(fd, b, sizeof b) != sizeof b) return perror("write"), 2;
    unsigned h[3] = {1, sw * 256 - 1, 0}; pwrite(fd, h, 12, 1024), pwrite(fd, "SWAPSPACE2", 10, 4086), fsync(fd), close(fd);
    if (swapon(f, 0)) return perror("swapon"), 2;
    setvbuf(stdout, 0, _IOLBF, 0);
    double end = now() + secs;
    for (int i = 0; i < P; i++) if (!fork()) _exit(worker(i, end));
    while (wait(&st) > 0) if (st) bad++, printf("  FAIL status %x\n", st);
    printf("#! pswpout %ld pswpin %ld thp_fault %ld split %ld collapse %ld\n", vm("pswpout"), vm("pswpin"), vm("thp_fault_alloc"), vm("thp_split_pmd"), vm("thp_collapse_alloc"));
    if (swapoff(f)) perror("swapoff"), bad++;
    unlink(f);
    printf("hugeswap: %d failed\n", bad);
    return bad != 0;
}
