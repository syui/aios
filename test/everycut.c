#define _GNU_SOURCE
// test/everycut.py の中で動くもの: 何人かで、作る、書きたす、縮める、名前を変える、消す (開いたままも) を、fsync や sync を
// はさみながらくり返す (書き出しが眠っているあいだに、ほかの人が空きの数と orphan の頭を変える)
//   everycut DIR PEOPLE ROUNDS
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

#define NAMES 24
static unsigned seed;
static unsigned rnd(unsigned n) { seed = seed * 1103515245 + 12345; return (seed >> 8) % n; }

static int person(const char *dir, int who, int rounds) {
    static char data[80 << 10];
    char a[300], b[300];
    int held[4] = {-1, -1, -1, -1}, bad = 0;
    seed = 77 + who;
    memset(data, 'a' + who, sizeof data);
    snprintf(a, sizeof a, "%s/%d", dir, who);
    if (mkdir(a, 0755) || chdir(a)) return 1;
    for (int r = 0; r < rounds; r++) {
        snprintf(a, sizeof a, "f%u", rnd(NAMES)), snprintf(b, sizeof b, "f%u", rnd(NAMES));
        int e = 0, h = rnd(4);
        switch (rnd(10)) {
        case 0: case 1: case 2: case 3: {
            int fd = open(a, O_RDWR | O_CREAT | (rnd(2) ? O_APPEND : O_TRUNC), 0644);
            if (fd < 0) { e = errno; break; }
            size_t n = rnd(sizeof data);
            if (write(fd, data, n) != (ssize_t)n) e = errno;
            if (rnd(3) == 0 && fsync(fd)) e = errno;
            close(fd);
            break;
        }
        case 4: if (truncate(a, rnd(30000))) e = errno; break;
        case 5: if (rename(a, b)) e = errno; break;
        case 6: if (unlink(a)) e = errno; break;
        case 7: // 開いたまま消す (orphan)
            if (held[h] >= 0) close(held[h]);
            held[h] = open(a, O_RDWR);
            if (held[h] >= 0 && unlink(a)) e = errno;
            break;
        case 8:
            snprintf(b, sizeof b, "d%u", rnd(4));
            if (mkdir(b, 0755) && errno == EEXIST && rmdir(b)) e = errno;
            if (setxattr(a, "user.who", data, rnd(200), 0)) e = errno;
            break;
        case 9: if (rnd(4) == 0) sync(); else if (link(a, b)) e = errno; break;
        }
        // 1 人は、ときどき大きなトランザクションを 2 つ続けて (小さいジャーナルでは、2 つめが輪を回って前のものに重なる)
        if (who == 0 && r % 40 == 39) {
            for (int i = 0; i < 1100; i++) {
                snprintf(b, sizeof b, "m%d", i), mkdir(b, 0755);
                if (i % 550 == 549) sync();
            }
            for (int i = 0; i < 1100; i++) snprintf(b, sizeof b, "m%d", i), rmdir(b);
        }
        // 1 人は、ときどきすきまだらけの大きなファイルを切りつめる (すこしずつ外すあいだ、大きさを変えたまま orphan の並びに)
        if (who == 1 && r % 30 == 29) {
            int fd = open("cut", O_RDWR | O_CREAT, 0644);
            for (int i = 0; i < 3000; i++) if (pwrite(fd, data, 1024, i * 8192L) != 1024) e = errno;
            // キャッシュを捨てて、木の葉をディスクから読みながら切りつめさせ、見えたらすぐコミットさせる: とちゅうの形がディスクに出る
            int dc = open("/proc/sys/vm/drop_caches", O_WRONLY);
            fsync(fd), write(dc, "3", 1), close(dc);
            pid_t p = fork();
            if (!p) {
                struct stat s;
                while (!fstat(fd, &s) && s.st_size != 5000) sched_yield();
                _exit(fsync(fd) != 0);
            }
            if (ftruncate(fd, 5000)) e = errno;
            int st;
            if (waitpid(p, &st, 0) != p || st) e = EIO;
            close(fd);
        }
        // 相手のいないもの (ENOENT、EEXIST) はふつう
        if (e && e != ENOENT && e != EEXIST) printf("everycut: %d: %s: %s\n", who, a, strerror(e)), bad = 1;
    }
    return bad;
}

int main(int argc, char **argv) {
    if (argc < 4) return 2;
    int bad = 0, st;
    setvbuf(stdout, 0, _IOLBF, 0);
    for (int i = 0; i < atoi(argv[2]); i++)
        if (!fork()) _exit(person(argv[1], i, atoi(argv[3])));
    while (wait(&st) > 0) bad += st != 0;
    sync();
    printf("everycut: ran, %d failed\n", bad);
    return bad != 0;
}
