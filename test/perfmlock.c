// perf の輪のページは、1 人に CPU ごとに perf_event_mlock_kb、こえた分は RLIMIT_MEMLOCK まで (Linux の
// perf_mmap_calc_limits)。前は数えておらず、ふつうの人が 1 回の mmap で機械のメモリをみな取れた
#define _GNU_SOURCE
#include <errno.h>
#include <linux/perf_event.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <unistd.h>

static int bad;
static int ev(void) {
    struct perf_event_attr a = { .type = PERF_TYPE_SOFTWARE, .size = sizeof a, .config = PERF_COUNT_SW_TASK_CLOCK, .sample_period = 1000000, .exclude_kernel = 1, .exclude_hv = 1, .disabled = 1 };
    int f = syscall(SYS_perf_event_open, &a, 0, -1, -1, 0);
    if (f < 0) printf("  perf_event_open: errno %d\n", errno), bad++;
    return f;
}
static void *ring(int f, long n, int err) {
    void *p = mmap(0, (n + 1) * 4096, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0);
    if ((p == MAP_FAILED ? errno : 0) != err) printf("  a ring of %ld + 1 pages: errno %d, not %d\n", n, p == MAP_FAILED ? errno : 0, err), bad++;
    return p;
}

int main(void) {
    long kb = 516, cpus = sysconf(_SC_NPROCESSORS_ONLN), n = 1;
    FILE *g = fopen("/proc/sys/kernel/perf_event_mlock_kb", "r");
    if (g) fscanf(g, "%ld", &kb), fclose(g);
    long most = kb / 4 * cpus;
    while (n * 2 + 1 <= most) n *= 2;
    struct rlimit none = { 0, 0 };
    setrlimit(RLIMIT_MEMLOCK, &none);
    int a = ev(), b = ev(), c = ev();
    // 大きすぎるもの
    ring(a, 1 << 22, EPERM);
    // 1 人の分まではよく、つぎはこえるので断る。返せばまた取れる
    void *p = ring(a, n, 0);
    ring(b, n, EPERM);
    munmap(p, (n + 1) * 4096), close(a);
    ring(b, n, 0);
    ring(c, n, EPERM);
    printf("perfmlock: %d bad (%ld pages for each user)\n", bad, most);
    return !!bad;
}
