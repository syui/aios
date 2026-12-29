// System V のメッセージの列と共有メモリ: たくさんあっても、たくさん待っていても、1 つの操作は遅くならないか。待つ人へ来た順に
// 渡るか、まん中を外した大きなかたまりをすぐ外せるか、IPC の namespace を移ったあとと、なくなったあと。ふつうの人で
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/mman.h>
#include <sys/msg.h>
#include <sys/prctl.h>
#include <sys/sem.h>
#include <sys/shm.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define WAITERS 1500
#define SEGS 3000
#define KEY 0x1bc00000
static int bad, id[SEGS];
struct m {
    long type;
    char data[8192];
};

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
static int err(long r) { return r < 0 ? errno : 0; }
static long meminfo(const char *what) {
    char line[128];
    long kb = -1;
    FILE *f = fopen("/proc/meminfo", "r");
    while (f && fgets(line, sizeof line, f))
        if (!strncmp(line, what, strlen(what)))
            kb = atol(line + strlen(what) + 1);
    if (f)
        fclose(f);
    return kb;
}

// ---- メッセージの列
static int q;
static int put(long type, size_t n, int flags) {
    static struct m m;
    m.type = type;
    return err(msgsnd(q, &m, n, flags));
}
static long get(long type, size_t n, int flags) {
    static struct m m;
    return msgrcv(q, &m, n, type, flags) < 0 ? -errno : m.type;
}
static pid_t taker(long type, size_t n, int flags, long want) {
    pid_t c = fork();
    if (!c)
        prctl(PR_SET_PDEATHSIG, SIGKILL), _exit(get(type, n, flags) != want);
    return c;
}
// c が msgrcv か msgsnd で眠るまで
static void asleep(pid_t c) {
    char p[32], b[512];
    snprintf(p, sizeof p, "/proc/%d/stat", c);
    for (int i = 0; i < 3000; i++, usleep(1000)) {
        FILE *f = fopen(p, "r");
        size_t n = f ? fread(b, 1, sizeof b - 1, f) : 0;
        b[n] = 0;
        if (f)
            fclose(f);
        char *s = strrchr(b, ')');
        if (s && s[2] == 'S')
            return;
    }
}
static double pingpong(void) {
    double best = 1e9;
    for (int j = 0; j < 10; j++) {
        double t = now();
        for (int i = 0; i < 20; i++)
            if (put(1, 8, IPC_NOWAIT) || get(1, 8, IPC_NOWAIT) != 1)
                perror("pingpong"), bad++;
        t = (now() - t) / 20, best = t < best ? t : best;
    }
    return best;
}
static int status(pid_t c) {
    int st = -1;
    waitpid(c, &st, 0);
    return st;
}
static void queues(void) {
    q = msgget(IPC_PRIVATE, 0600);
    // 合う人へじかに: 小さすぎる口の人は E2BIG、つぎの人が受ける
    pid_t a = taker(5, 4, 0, -E2BIG), b;
    asleep(a), b = taker(5, 100, 0, 5), asleep(b);
    pid_t c = taker(-9, 100, 0, 6);
    asleep(c);
    same("sent past one with a small buffer", put(5, 50, IPC_NOWAIT), 0);
    same("the small one: E2BIG", status(a), 0), same("the next one takes it", status(b), 0);
    same("the third waits for another", put(6, 50, IPC_NOWAIT), 0), same("and takes it", status(c), 0);
    struct msqid_ds d;
    msgctl(q, IPC_STAT, &d);
    same("nothing is left in the queue", d.msg_qnum, 0), same("the last who took", d.msg_lrpid, c), same("the last who sent", d.msg_lspid, getpid());
    // 選びかたのちがう人 (その型でないもの、9 までの型、何でも、その型) がいっしょに待つ: 合う人のうち、はじめに来た人へ
    static const struct { long type, flags, got; } w[4] = {{5, MSG_EXCEPT, 6}, {-9, 0, 5}, {0, 0, 7}, {7, 0, 7}};
    static const struct { long type, to; } sent[4] = {{5, 1}, {6, 0}, {7, 2}, {7, 3}};
    pid_t p[4];
    for (int i = 0; i < 4; i++)
        p[i] = taker(w[i].type, 100, w[i].flags, w[i].got), asleep(p[i]);
    for (int i = 0; i < 4; i++) {
        put(sent[i].type, 10, IPC_NOWAIT), msgctl(q, IPC_STAT, &d);
        same("to the first who wants it", d.msg_lrpid == p[sent[i].to], 1);
    }
    for (int i = 0; i < 4; i++)
        same("and what it wants", status(p[i]), 0);
    // いっぱいの列: 空いたら入る
    same("one half", put(1, 8192, IPC_NOWAIT), 0), same("the other half", put(2, 8192, IPC_NOWAIT), 0), same("full", put(3, 1, IPC_NOWAIT), EAGAIN);
    if (!(a = fork()))
        _exit(put(3, 4096, 0));
    asleep(a), same("take one", get(1, 8192, IPC_NOWAIT), 1), same("the one who waited has sent", status(a), 0);
    same("the second first", get(0, 8192, IPC_NOWAIT), 2), same("then what waited", get(0, 8192, IPC_NOWAIT), 3);
    // 消す
    a = taker(1, 1, 0, -EIDRM), asleep(a);
    msgctl(q, IPC_RMID, 0), same("removed under a waiter: EIDRM", status(a), 0);

    q = msgget(IPC_PRIVATE, 0600);
    double one = pingpong();
    for (int i = 0; i < WAITERS; i++)
        a = taker(7, 8, 0, 7);
    asleep(a);
    check("send and receive in a queue with 1500 who wait for others", one, pingpong());
    double t = now();
    for (int i = 0; i < WAITERS; i++)
        put(7, 8, 0);
    printf("   1500 given to those: %.1f us each\n", (now() - t) / WAITERS);
    int st, wrong = 0;
    while (wait(&st) > 0)
        wrong += st != 0;
    same("each took one", wrong, 0);
    msgctl(q, IPC_RMID, 0);
}

// ---- 共有メモリ
static double turn(void) {
    double best = 1e9;
    for (int j = 0; j < 10; j++) {
        double t = now();
        for (int i = 0; i < 20; i++) {
            int s = shmget(KEY + SEGS + i, 4096, IPC_CREAT | 0600);
            char *p = shmat(s, 0, 0);
            if (p == (void *)-1 || shmdt(p) || shmctl(s, IPC_RMID, 0))
                perror("turn"), bad++;
        }
        t = (now() - t) / 20, best = t < best ? t : best;
    }
    return best;
}
static void memory(void) {
    double one = turn();
    for (int i = 0; i < SEGS; i++)
        if ((id[i] = shmget(KEY + i, 4096, IPC_CREAT | 0600)) < 0) {
            perror("shmget"), bad++;
            break;
        }
    check("make, attach, detach and remove among 3000", one, turn());
    // つないだまま消したもの
    for (int i = 0; i < SEGS; i++)
        if (shmat(id[i], 0, 0) == (void *)-1 || shmctl(id[i], IPC_RMID, 0)) {
            perror("shmat"), bad++;
            break;
        }
    check("and among 3000 removed but attached", one, turn());
    struct shmid_ds d;
    same("one of them: attached", shmctl(id[9], IPC_STAT, &d) ? -errno : d.shm_nattch, 1);
    same("its key", d.shm_perm.__key, 0), same("the key is free", err(shmget(KEY + 9, 1, 0)), ENOENT);

    // 大きなかたまり
    same("more than there is: ENOMEM", err(shmget(IPC_PRIVATE, 1ul << 44, 0600)), ENOMEM);
    size_t n = 1ul << 40;
    int s = shmget(IPC_PRIVATE, n, 0600 | SHM_NORESERVE);
    char *p = shmat(s, 0, 0);
    if (p == (void *)-1)
        perror("a big one"), bad++;
    p[0] = p[n - 1] = 1;
    munmap(p + 4096, n - 8192);
    double t = now();
    same("detach 1 TiB with a hole", err(shmdt(p)), 0);
    t = now() - t;
    printf("%s in %.0f us\n", t < 20000 ? "ok" : "FAIL", t), bad += t >= 20000;
    shmctl(s, IPC_STAT, &d), same("both ends are gone", d.shm_nattch, 0);
    p = shmat(s, 0, 0), munmap(p, 4096);
    same("detach where the first page is gone", err(shmdt(p)), 0);
    shmctl(s, IPC_STAT, &d), same("all of it is gone", d.shm_nattch, 0);
    shmctl(s, IPC_RMID, 0);
}

// ---- namespace
static void line(const char *path, const char *form, int n) {
    char b[64];
    int f = open(path, O_WRONLY), k = snprintf(b, sizeof b, form, n, n);
    if (f < 0 || write(f, b, k) != k)
        perror(path), bad++;
    close(f);
}
static int spaces(int go, int back) {
    // SEM_UNDO は、移るときに足す
    int sem = semget(IPC_PRIVATE, 1, 0600), s = shmget(IPC_PRIVATE, 8192, 0600);
    struct sembuf o = {0, 5, SEM_UNDO};
    semop(sem, &o, 1);
    char *p = shmat(s, 0, 0);
    write(go, &sem, sizeof sem);
    int uid = getuid(), gid = getgid();
    if (unshare(CLONE_NEWUSER | CLONE_NEWIPC))
        return perror("unshare"), 1;
    // (Linux 7.5 から、地図にない人は作れない: EOVERFLOW)
    line("/proc/self/setgroups", "deny", 0), line("/proc/self/uid_map", "%d %d 1", uid), line("/proc/self/gid_map", "%d %d 1", gid);
    char c;
    write(go, "u", 1), read(back, &c, 1);
    same("detach from another namespace", err(shmdt(p)), 0);
    // この中のものは、終わったら消える
    s = shmget(IPC_PRIVATE, 64 << 20, 0600), p = shmat(s, 0, 0);
    if (p == (void *)-1)
        return perror("shmat"), 1;
    memset(p, 1, 64 << 20);
    write(go, "m", 1), read(back, &c, 1);
    return bad;
}

int main(void) {
    queues(), memory();
    int go[2], back[2], sem, st;
    char c;
    if (pipe(go) || pipe(back))
        return 1;
    long before = meminfo("Shmem:");
    pid_t k = fork();
    if (!k)
        bad = 0, _exit(spaces(go[1], back[0]));
    close(go[1]);
    read(go[0], &sem, sizeof sem), read(go[0], &c, 1);
    same("left the namespace: SEM_UNDO is done", semctl(sem, 0, GETVAL), 0);
    write(back[1], "x", 1), read(go[0], &c, 1);
    long full = meminfo("Shmem:");
    write(back[1], "x", 1), waitpid(k, &st, 0), same("the child", st, 0);
    long after = 0;
    for (int i = 0; i < 200 && (after = meminfo("Shmem:")) > before + 8192; i++)
        usleep(10000);
    int ok = full > before + 50000 && after < before + 8192;
    printf("%s 64 MiB left in a namespace that is gone: %ld -> %ld -> %ld kB\n", ok ? "ok" : "FAIL", before, full, after), bad += !ok;
    printf("ipccrowd: %d bad\n", bad);
    return bad != 0;
}
