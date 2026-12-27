// System V のセマフォ: たくさんの組、SEM_UNDO、待つ人がいても、1 つの操作と終わるのは遅くならないか。通れるようになった人だけが、来た
// 順に通るか (あとから来た人に横から取られない)。ふつうの人で
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/prctl.h>
#include <sys/sem.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define SETS 8000
#define WAITERS 1500
#define KEY 0x5e000000
static int bad, id[SETS];

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e6 + t.tv_nsec / 1e3;
}
static void check(const char *what, double few, double many) {
    int ok = many < few * 6 + 3;
    printf("%s %s: %.1f -> %.1f us\n", ok ? "ok" : "FAIL", what, few, many), bad += !ok, fflush(stdout);
}
static void same(const char *what, long got, long want) {
    printf("%s %s: %ld\n", got == want ? "ok" : "FAIL", what, got), bad += got != want, fflush(stdout);
}
static int op(int s, int num, int by, int flags) {
    struct sembuf b = {num, by, flags};
    return semop(s, &b, 1) ? errno : 0;
}
static int val(int s, int num) { return semctl(s, num, GETVAL); }

// n この組に SEM_UNDO で 1 ずつ足して終わる子: [0] 1 つあたりの足す時間、[1] 終わる時間
static void undo(int n, double r[2]) {
    int p[2];
    if (pipe(p))
        exit(1);
    pid_t c = fork();
    if (!c) {
        double t = now();
        for (int i = 0; i < n; i++)
            if (op(id[i], 0, 1, SEM_UNDO))
                _exit(1);
        double v[2] = {(now() - t) / n, now()};
        write(p[1], v, sizeof v), _exit(0);
    }
    int st;
    double v[2] = {0, 0};
    waitpid(c, &st, 0);
    double end = now();
    read(p[0], v, sizeof v), close(p[0]), close(p[1]);
    r[0] = v[0], r[1] = (end - v[1]) / n;
    if (st)
        printf("FAIL the child: %x\n", st), bad++;
}
// semop と semget の時間 (いちばん速かった組で)
static double turn(int k) {
    double best = 1e9;
    for (int j = 0; j < 10; j++) {
        double t = now();
        for (int i = 0; i < 20; i++)
            if (k ? semget(KEY + i, 1, 0) < 0 : op(id[0], 1, i & 1 ? -1 : 1, 0))
                perror("turn"), bad++;
        t = (now() - t) / 20, best = t < best ? t : best;
    }
    return best;
}
static void waiting(int s, int num, long n) {
    for (int i = 0; i < 3000 && semctl(s, num, GETNCNT) != n; i++)
        usleep(1000);
}

int main(void) {
    // あとから来た人に取られない、来た順に
    int s = semget(IPC_PRIVATE, 3, 0600), p[2];
    if (s < 0)
        return perror("semget"), 1;
    pipe(p);
    for (int i = 0; i < 5; i++) {
        if (!fork()) {
            char c = '0' + i;
            prctl(PR_SET_PDEATHSIG, SIGKILL);
            if (op(s, 0, -1, 0))
                c = '?';
            write(p[1], &c, 1), _exit(0);
        }
        waiting(s, 0, i + 1);
    }
    char got[6] = "";
    long stolen = 0;
    for (int i = 0; i < 5; i++) {
        op(s, 0, 1, 0), stolen += !op(s, 0, -1, IPC_NOWAIT);
        if (!stolen)
            read(p[0], got + i, 1);
    }
    same("taken from under the ones who wait", stolen, 0);
    same("they pass in the order they came", !strcmp(got, "01234"), 1);
    for (int i = 0; i < stolen; i++)
        op(s, 0, 1, 0);
    while (wait(0) > 0)
        ;
    // 2 つの操作: みなできるまで、どれもしない
    if (!fork()) {
        struct sembuf b[2] = {{1, -1, 0}, {2, -1, 0}};
        _exit(semop(s, b, 2) != 0);
    }
    waiting(s, 1, 1), op(s, 1, 1, 0), waiting(s, 2, 1);
    same("half of a pair: the first is still there", val(s, 1), 1);
    same("and it waits for the second", semctl(s, 2, GETNCNT), 1);
    op(s, 2, 1, 0);
    int st = -1;
    wait(&st), same("the pair passes at once", st, 0), same("and took both", val(s, 1) + val(s, 2), 0);
    // 待っているあいだに消す
    if (!fork())
        _exit(op(s, 0, -1, 0) != EIDRM);
    waiting(s, 0, 1), semctl(s, 0, IPC_RMID), wait(&st), same("removed under a waiter: EIDRM", st, 0);

    // たくさんの組
    int n = 0;
    for (; n < 20; n++)
        id[n] = semget(KEY + n, 2, IPC_CREAT | 0600);
    double few[2], many[2], one = turn(0), get = turn(1);
    undo(20, few), undo(20, few);
    double t = now();
    for (; n < SETS; n++)
        if ((id[n] = semget(KEY + n, 2, IPC_CREAT | 0600)) < 0) {
            perror("semget"), bad++;
            break;
        }
    check("each of 8000 sets made", get, (now() - t) / (n - 20));
    check("one found by its key among them", get, turn(1));
    undo(n, many);
    check("SEM_UNDO in each of them", few[0], many[0]);
    check("the end of that process, each", few[1], many[1]);
    long left = 0;
    for (int i = 0; i < n; i++)
        left += val(id[i], 0);
    same("all undone", left, 0);
    // たくさんの待つ人
    double go[2];
    for (int k = 0; k < 2; k++) {
        int w = k ? WAITERS : 100;
        for (int i = 0; i < w; i++)
            if (!fork())
                prctl(PR_SET_PDEATHSIG, SIGKILL), _exit(op(id[0], 0, -1, 0));
        waiting(id[0], 0, w);
        same("waiters", semctl(id[0], 0, GETNCNT), w);
        if (k)
            check("another semaphore of a set with 1500 who wait", one, turn(0));
        t = now();
        op(id[0], 0, w, 0), go[k] = (now() - t) / w;
        while (wait(0) > 0)
            ;
    }
    check("100 and 1500 let go at once, each", go[0], go[1]);
    same("and nothing is left", val(id[0], 0), 0);
    while (n)
        semctl(id[--n], 0, IPC_RMID);
    printf("semcrowd: %d bad\n", bad);
    return bad != 0;
}
