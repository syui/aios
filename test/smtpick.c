// 1 つのコアにスレッドが 2 つある CPU (SMT、ハイパースレッディング) で、働くものを空いているコアに分けるか (Linux の select_idle_core と
// 負荷分散):
//   spread   コアの数だけのプログラムを同時に働かせると、それぞれがちがうコアに
//   move     こみあっているときに始まったものは、あとからコアが空けば、そこへ移る
//   calm     CPU が空いているあいだは、だれかが起きても、計算しているものは引っこさない
//   fast     速さのちがうコアがあれば (コマンドラインの aios.rank=1,1,9,9)、1 つだけ働くものは、いちばん速いコアに。遅いコアにいても、速いのが空けば移る
//   stay     眠っては起きるものは、ほかがひまなら、同じ CPU に戻る (キャッシュが温かい)
//   smtpick  Linux でもそのまま通る。SMT のない機械では calm と stay だけ。QEMU なら AIOS_SMP=4,cores=2,threads=2 (動かす機械の CPU の数まで: こえると、ホストに止められた CPU を待つ)
#define _GNU_SOURCE
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MAX 256
static int core_of[MAX], ncpu, ncore, threads, bad;
static volatile int *at, *moves; // それぞれが、いまいる CPU と、CPU の変わった数

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void look(void) {
    cpu_set_t s;
    sched_getaffinity(0, sizeof s, &s);
    memset(core_of, -1, sizeof core_of);
    for (int c = 0; c < MAX; c++) {
        char p[100], b[100] = "";
        int first = c;
        if (!CPU_ISSET(c, &s)) continue;
        sprintf(p, "/sys/devices/system/cpu/cpu%d/topology/thread_siblings_list", c);
        FILE *f = fopen(p, "r");
        if (f) first = fgets(b, sizeof b, f) ? atoi(b) : c, fclose(f);
        core_of[c] = first, ncpu++, ncore += first == c;
    }
    threads = ncore ? ncpu / ncore : 1;
}

// k 番めの働くもの: secs のあいだ計算しつづける
static pid_t burn(int k, double secs) {
    pid_t p = fork();
    if (p) return p;
    prctl(PR_SET_PDEATHSIG, SIGKILL);
    for (double end = now() + secs; now() < end;) {
        int c = sched_getcpu();
        moves[k] += c != at[k], at[k] = c;
    }
    _exit(0);
}

// いま n こがいるコアの数
static int cores(int n) {
    int seen[MAX] = {0}, k = 0;
    for (int i = 0; i < n; i++) {
        int c = at[i] >= 0 ? core_of[at[i]] : -1;
        if (c >= 0 && !seen[c]++) k++;
    }
    return k;
}

// 1 秒のあいだに何度か見て、いちばん多かった数の割合 (ほかのプログラムがたまに走っても、ふだんどうかを見る)
static int settled(int n, int want) {
    int ok = 0;
    for (int i = 0; i < 50; i++) usleep(20000), ok += cores(n) >= want;
    return ok * 2;
}

static void reap(void) { while (wait(0) > 0); }

// コアの数だけ (ncore が 3 つからは、1 つ残す: ほかのプログラムのために) 働かせて、それぞれがちがうコアにいた % (move なら、はじめは CPU の数だけ)
static int n;
static int apart(int move) {
    n = ncore > 2 ? ncore - 1 : ncore;
    int all = move ? ncpu : n;
    for (int i = 0; i < all; i++) at[i] = -1, burn(i, !move ? 1.6 : i < n ? 2.6 : 0.8);
    usleep(move ? 1300000 : 300000);
    int pc = settled(n, n);
    return reap(), pc;
}

static int woke, moved;
static int calm(void) {
    pid_t two[2];
    for (int i = 0; i < 2; i++) at[i] = -1, moves[i] = 0, two[i] = burn(i, 60);
    usleep(200000);
    moved = moves[0] + moves[1], woke = 0;
    for (double e = now() + 1; now() < e; woke++) usleep(3000);
    moved = moves[0] + moves[1] - moved;
    kill(two[0], SIGKILL), kill(two[1], SIGKILL), reap();
    return moved * 10 < woke;
}

// 速いコアの数だけをはじめにふさいでから、もう 1 つを: ふさいだものが終われば、速いコアへ
static int rank[MAX], top;
static int fast(void) {
    int k = 0, ok = 0;
    for (int c = 0; c < ncpu; c++) k += rank[c] == top;
    for (int i = 0; i < k; i++) at[i] = -1, burn(i, 0.5);
    usleep(100000), at[k] = -1, burn(k, 2.2), usleep(900000);
    for (int i = 0; i < 50; i++) usleep(20000), ok += at[k] >= 0 && rank[at[k]] == top;
    return reap(), ok * 2;
}

static void ranks(void) {
    char b[4096] = "", *p;
    FILE *f = fopen("/proc/cmdline", "r");
    if (f) p = fgets(b, sizeof b, f), fclose(f);
    if (!(p = strstr(b, "aios.rank="))) return;
    for (int c = 0; c < ncpu && (*p == '=' || *p == ',' || !c); c++) rank[c] = strtol(c ? p + 1 : p + 10, &p, 10), top = rank[c] > top ? rank[c] : top;
}

static int stay(void) {
    int same = 0, last = sched_getcpu();
    for (int i = 0; i < 200; i++) {
        usleep(2000);
        for (double e = now() + 0.0002; now() < e;);
        int c = sched_getcpu();
        same += c == last, last = c;
    }
    return same;
}

static void say(const char *what, int ok) { printf(ok ? "  %s: " : "  FAIL %s: ", what), bad += !ok; }

// どれも 3 度まで (ほかのプログラムが、ちょうど走っていたら)
int main(void) {
    int v = 0, ok = 0;
    setlinebuf(stdout);
    look();
    at = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    moves = at + 512;
    printf("  %d cpus, %d cores\n", ncpu, ncore);
    for (int m = 0; m < 2 && threads > 1 && ncore > 1; m++) {
        for (int i = v = 0; i < 3 && v < 70; i++) v = apart(m);
        say(m ? "move" : "spread", v >= 70);
        printf("%d%% of the time, each of the %d %son its own core\n", v, n, m ? "left " : "");
    }
    if (ncpu > 3) {
        for (int i = 0; i < 3 && !ok; i++) ok = calm();
        say("calm", ok), printf("two busy programs moved %d times while another woke %d times\n", moved, woke);
    }
    ranks();
    if (top) {
        for (int i = v = 0; i < 3 && v < 70; i++) v = fast();
        say("fast", v >= 70), printf("%d%% of the time on the fastest cores\n", v);
    }
    for (int i = v = 0; i < 3 && v < 120; i++) v = stay();
    say("stay", v >= 120), printf("%d of 200 times on the same cpu\n", v);
    printf("smtpick: %d failed\n", bad);
    return bad != 0;
}
