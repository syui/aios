// 1 つのパイプを、何人かが同時に splice でファイルへ (ほかに read と vmsplice で) 取り出す: どのバイトも
// ちょうど 1 度だけ、だれかのところに順に出る (Linux は書くあいだ pipe->mutex を持つ)
//   splicelock DIR...
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

enum { WORDS = 1 << 19, MEN = 5 };
static int bad;

static void die(const char *w) {
    printf("FAIL %s: %s\n", w, strerror(errno));
    _exit(1);
}

// who 番目の人: p から取れるだけ取って out へ
static void man(int who, int p, int out) {
    static char buf[16384] __attribute__((aligned(4096)));
    static const size_t len[MEN] = {4096, 65536, 12, 16384, 8192};
    for (;;) {
        ssize_t n;
        if (who < 3) {
            n = splice(p, 0, out, 0, len[who], 0);
        } else if (who == 3) {
            n = read(p, buf, len[who]);
            if (n > 0 && write(out, buf, n) != n) die("write");
        } else {
            struct iovec v = {buf, len[who]};
            n = vmsplice(p, &v, 1, 0);
            if (n > 0 && write(out, buf, n) != n) die("write");
        }
        if (n < 0) die("take");
        if (n == 0) break;
    }
    _exit(0);
}

static void in(const char *dir) {
    int p[2], out[MEN];
    if (pipe(p)) die("pipe");
    for (int i = 0; i < MEN; i++) {
        out[i] = open(dir, O_TMPFILE | O_RDWR, 0600);
        if (out[i] < 0) die("tmpfile");
        if (!fork()) {
            close(p[1]);
            man(i, p[0], out[i]);
        }
    }
    close(p[0]);
    static unsigned w[1024];
    for (unsigned n = 0; n < WORDS;) {
        for (int i = 0; i < 1024; i++) w[i] = n++;
        if (write(p[1], w, sizeof w) != sizeof w) die("fill");
    }
    close(p[1]);
    int s, lost = 0, twice = 0, order = 0;
    for (int i = 0; i < MEN; i++) {
        wait(&s);
        bad += s != 0;
    }
    static unsigned char seen[WORDS];
    memset(seen, 0, sizeof seen);
    for (int i = 0; i < MEN; i++) {
        lseek(out[i], 0, SEEK_SET);
        long last = -1;
        ssize_t n;
        while ((n = read(out[i], w, sizeof w)) > 0)
            for (int k = 0; k < n / 4; k++) {
                if (w[k] >= WORDS || (long)w[k] <= last) order++;
                else last = w[k];
                if (w[k] < WORDS && seen[w[k]]++) twice++;
            }
        close(out[i]);
    }
    for (int i = 0; i < WORDS; i++) lost += !seen[i];
    int ok = !lost && !twice && !order;
    printf("%s %s: %d words, %d lost, %d twice, %d out of order\n", ok ? "ok  " : "FAIL", dir, WORDS, lost, twice, order);
    bad += !ok;
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IONBF, 0);
    for (int i = 1; i < argc; i++) in(argv[i]);
    if (argc < 2) in(".");
    printf("splicelock: %d failed\n", bad);
    return bad != 0;
}
