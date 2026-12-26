// test/extindex.py の init: 索引 (htree) のあるディレクトリを名前で引いて、足して、もう一度引く。
// HAVE こは Linux の道具が作ったもの (中身は番号)、MORE こはここで足す。名前は extindex.py の name() と同じ
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <unistd.h>

static void name(char *p, int i) {
    p += sprintf(p, "/d/%s%d-", i % 3 ? "f" : "あい", i);
    for (int k = 0; k < i * 7 % 90; k++) *p++ = 'a' + (i + k) % 26;
    *p = 0;
}

int main(void) {
    char p[300], b[20];
    int miss = 0, wrong = 0, refused = 0, lost = 0, c = open("/dev/console", O_RDWR);
    if (c >= 0) dup2(c, 1), dup2(c, 2);
    for (int i = 0; i < HAVE; i++) {
        name(p, i);
        int f = open(p, O_RDONLY), n = f < 0 ? -1 : (int)read(f, b, 19);
        if (f < 0) { miss++; continue; }
        b[n > 0 ? n : 0] = 0;
        wrong += n <= 0 || atoi(b) != i;
        close(f);
    }
    for (int i = HAVE; i < HAVE + MORE; i++) {
        name(p, i);
        int f = open(p, O_WRONLY | O_CREAT | O_EXCL, 0644);
        if (f < 0) refused++;
        else close(f);
    }
    for (int i = 0; i < HAVE + MORE; i++) {
        struct stat s;
        name(p, i);
        lost += stat(p, &s) != 0;
    }
    printf("extindex: miss %d wrong %d refused %d lost %d.\n", miss, wrong, refused, lost);
    fflush(stdout);
    sync();
    reboot(RB_AUTOBOOT);
    for (;;) pause();
}
