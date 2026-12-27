// CPU の多い機械と、メモリの多い機械で (大きさにはよらない: 小さくても通る):
//   CPU の数と印 (sched_getaffinity、/proc/stat、/sys の online と topology、Cpus_allowed) が合い、どの CPU にも移れて、みなで同時に働ける
//   ページの中身が、ほかのページとまざらない。memmap=大きさ$はじめ のあるコマンドラインなら、そこのページは配られず、上のほうを使っている
//   bigbox   root で (/proc/self/pagemap のページの番号)。Linux でもそのまま通る
// 大きな機械は、QEMU なら AIOS_SMP=24 AIOS_MEM=96G AIOS_ARGS='memmap=66G$4G' (使わないメモリはホストも用意しない):
// .github/workflows/unix.yml
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/sysinfo.h>
#include <sys/wait.h>
#include <unistd.h>

static int bad;
#define CHECK(c, ...) ((c) ? 0 : (bad++, printf("  FAIL "), printf(__VA_ARGS__), printf(" (%s)\n", strerror(errno))))

static char *slurp(const char *p) {
    static char b[4][1 << 16];
    static int k;
    char *s = b[k++ % 4];
    int fd = open(p, O_RDONLY), n = fd < 0 ? -1 : 0, r;
    while (fd >= 0 && (r = read(fd, s + n, (1 << 16) - 1 - n)) > 0) n += r;
    if (fd >= 0) close(fd);
    s[n < 0 ? 0 : n] = 0;
    return s;
}

// Linux の %*pb と %*pbl: n こまでの組を、32 こごとにコンマで区切った 16 進と、並びで
static void hex(const cpu_set_t *s, int n, char *o) {
    int bits = n % 32 ? n % 32 : 32;
    for (int at = n - bits; at >= 0; at -= 32, bits = 32) {
        unsigned v = 0;
        for (int i = 0; i < bits; i++) v |= (unsigned)CPU_ISSET(at + i, s) << i;
        o += sprintf(o, "%s%0*x", at == n - bits ? "" : ",", (bits + 3) / 4, v);
    }
}

static void list(const cpu_set_t *s, char *o) {
    const char *sep = "";
    *o = 0;
    for (int i = 0, a; i < CPU_SETSIZE; i++, sep = ",") {
        while (i < CPU_SETSIZE && !CPU_ISSET(i, s)) i++;
        if (i == CPU_SETSIZE) break;
        for (a = i; i + 1 < CPU_SETSIZE && CPU_ISSET(i + 1, s);) i++;
        o += a == i ? sprintf(o, "%s%d", sep, a) : sprintf(o, "%s%d-%d", sep, a, i);
    }
}

static const char *line(const char *all, const char *key, char *o) {
    const char *p = strstr(all, key);
    *o = 0;
    if (p) p += strlen(key), p += strspn(p, " \t"), sprintf(o, "%.*s", (int)strcspn(p, "\n"), p);
    return o;
}

static atomic_int here, together;
static atomic_long sum;
static int ncpu;

// 自分の CPU に移り、みながそろうまで待ってから、いっしょに足す
static void *work(void *a) {
    int c = (long)a;
    cpu_set_t s;
    CPU_ZERO(&s);
    CPU_SET(c, &s);
    if (sched_setaffinity(0, sizeof s, &s) || sched_getcpu() != c) return (void *)1;
    here++;
    while (here < ncpu) sched_yield();
    for (int i = 0; i < 2000; i++) {
        sum += c + 1;
        if (i % 100 == 0) sched_yield(), getppid();
    }
    if (sched_getcpu() == c) together++;
    return 0;
}

static void cpus(void) {
    cpu_set_t all;
    char want[1000], got[1000], p[200];
    int n, conf = sysconf(_SC_NPROCESSORS_CONF);
    CPU_ZERO(&all);
    CHECK(!sched_getaffinity(0, sizeof all, &all), "sched_getaffinity");
    n = CPU_COUNT(&all);
    int in_stat = 0;
    for (char *l = slurp("/proc/stat"); (l = strstr(l, "\ncpu")); l += 4) in_stat++;
    CHECK(in_stat >= n, "/proc/stat has %d cpus, the mask has %d", in_stat, n);
    const char *st = slurp("/proc/self/status");
    // 起きていない CPU も数える機械では、印の桁はその分 (Linux の nr_cpu_ids)
    line(st, "Cpus_allowed:", got), hex(&all, conf, want);
    CHECK(!strcmp(got, want) || strlen(got) > strlen(want), "Cpus_allowed: %s, not %s", got, want);
    line(st, "Cpus_allowed_list:", got), list(&all, want);
    CHECK(!strcmp(got, want), "Cpus_allowed_list: %s, not %s", got, want);
    line(slurp("/sys/devices/system/cpu/online"), "", got);
    CHECK(strlen(got) > 0, "no online");
    for (int i = 0; i < CPU_SETSIZE; i++) {
        if (!CPU_ISSET(i, &all)) continue;
        cpu_set_t core;
        CPU_ZERO(&core);
        sprintf(p, "/sys/devices/system/cpu/cpu%d/topology/core_cpus_list", i);
        const char *t = slurp(p);
        for (int a, b, k; sscanf(t, "%d%n", &a, &k) == 1; t += *t == ',') {
            for (t += k, b = a, *t == '-' && sscanf(t, "-%d%n", &b, &k) == 1 ? t += k : t; a <= b; a++) CPU_SET(a, &core);
        }
        sprintf(p, "/sys/devices/system/cpu/cpu%d/topology/core_cpus", i);
        line(slurp(p), "", got), hex(&core, conf, want);
        CHECK(CPU_ISSET(i, &core) && (!strcmp(got, want) || strlen(got) > strlen(want)), "cpu%d: core_cpus: %s, not %s", i, got, want);
    }
    // みなで同時に
    pthread_t th[CPU_SETSIZE];
    long expect = 0, ret;
    int k = 0;
    ncpu = n;
    for (int i = 0; i < CPU_SETSIZE; i++) {
        if (CPU_ISSET(i, &all)) CHECK(!pthread_create(&th[k++], 0, work, (void *)(long)i), "thread %d", i), expect += 2000L * (i + 1);
    }
    for (int i = 0; i < k; i++) {
        pthread_join(th[i], (void **)&ret);
        CHECK(!ret, "a thread did not get to its cpu"), here += ret;
    }
    CHECK(sum == expect && together == n, "the sum is %ld, not %ld; %d of %d on their cpus", (long)sum, expect, (int)together, n);
    printf("  %d cpus (%s)\n", n, line(slurp("/proc/self/status"), "Cpus_allowed:", got));
}

static uint64_t mix(uint64_t x) { return (x ^ x >> 31) * 0x9e3779b97f4a7c15; }

static void memory(void) {
    struct sysinfo si;
    sysinfo(&si);
    size_t pg = 4096, ram = si.totalram * si.mem_unit, avail = si.freeram * si.mem_unit, n = avail / 4;
    unsigned long long size = 0, from = 0;
    if (n > 512 << 20) n = 512 << 20;
    n &= ~(pg - 1);
    // 使わないところ (memmap=)。読めなければ 0
    char *a = strstr(slurp("/proc/cmdline"), "memmap="), u1 = 0, u2 = 0;
    if (a && sscanf(a, "memmap=%llu%c$%llu%c", &size, &u1, &from, &u2) == 4 && u1 == 'G' && u2 == 'G') size <<= 30, from <<= 30;
    else size = 0;
    uint64_t *m = mmap(0, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(m != MAP_FAILED, "mmap");
    if (m == MAP_FAILED) return;
    for (size_t i = 0; i < n / pg; i++) m[i * 512] = mix(i + 1), m[i * 512 + 511] = ~mix(i + 1);
    int fd = open("/proc/self/pagemap", O_RDONLY);
    uint64_t low = -1, high = 0, wrong = 0, inside = 0;
    for (size_t i = 0; i < n / pg; i++) {
        uint64_t e = 0;
        wrong += m[i * 512] != mix(i + 1) || m[i * 512 + 511] != ~mix(i + 1);
        if (pread(fd, &e, 8, ((size_t)m / pg + i) * 8) != 8 || !(e >> 63) || !(e & ((1ull << 55) - 1))) continue;
        uint64_t pa = (e & ((1ull << 55) - 1)) * pg;
        low = pa < low ? pa : low, high = pa > high ? pa : high;
        inside += size && pa >= from && pa < from + size;
    }
    CHECK(!wrong, "%llu pages with the bytes of others", (unsigned long long)wrong);
    CHECK(!inside, "%llu pages in the reserved range", (unsigned long long)inside);
    // 使わないところの上に RAM があるなら、そこまで使っている
    if (size && ram + size > from + size + (4ull << 30)) CHECK(high >= from + size, "no page above %llu GiB", (from + size) >> 30);
    // fork で分けて、書きかえても、もとはそのまま
    pid_t c = fork();
    if (!c) {
        for (size_t i = 0; i < n / pg; i += 7) m[i * 512] ^= 1;
        _exit(0);
    }
    int st;
    waitpid(c, &st, 0);
    for (size_t i = wrong = 0; i < n / pg; i++) wrong += m[i * 512] != mix(i + 1);
    CHECK(!st && !wrong, "after a fork: %llu pages changed", (unsigned long long)wrong);
    printf("  %zu MiB of %zu MiB, at %#llx to %#llx\n", n >> 20, ram >> 20, (unsigned long long)low, (unsigned long long)high);
    close(fd), munmap(m, n);
    // ファイルの中身も (ページキャッシュと、ディスクの DMA)
    char f[] = "/var/tmp/bigbox-XXXXXX";
    fd = mkstemp(f);
    if (fd < 0) return (void)CHECK(0, "mkstemp");
    unlink(f);
    static uint64_t b[8192];
    for (int i = 0; i < 512; i++) {
        for (int k = 0; k < 8192; k++) b[k] = mix(i * 8192 + k);
        if (write(fd, b, sizeof b) != sizeof b) return (void)CHECK(0, "write");
    }
    CHECK(!fsync(fd), "fsync");
    int dc = open("/proc/sys/vm/drop_caches", O_WRONLY);
    if (dc >= 0) CHECK(write(dc, "1", 1) == 1, "drop_caches"), close(dc);
    for (int i = wrong = 0; i < 512; i++) {
        CHECK(pread(fd, b, sizeof b, (off_t)i * sizeof b) == sizeof b, "read");
        for (int k = 0; k < 8192; k++) wrong += b[k] != mix(i * 8192 + k);
    }
    CHECK(!wrong, "a file: %llu words are wrong", (unsigned long long)wrong);
    close(fd);
}

int main(void) {
    setlinebuf(stdout);
    cpus();
    memory();
    printf("bigbox: %d failed\n", bad);
    return bad != 0;
}
