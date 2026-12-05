// O_SYNC と O_DSYNC (open と F_SETFL) の write が、ディスクまで書いてから戻るか (Linux の generic_write_sync)。
// /proc/meminfo の Dirty で見る: 1 MiB 書いて Dirty が 512 kB より増えたら、書き残しがある
//   plain        ふつうに開いて write: 書き残す (はかり方のたしかめ)
//   O_DSYNC      open の O_DSYNC で write / pwrite / writev: 書き残さない
//   O_SYNC       open の O_SYNC で write: 書き残さない
//   RWF_DSYNC    pwritev2 の RWF_DSYNC: 書き残さない
//   F_SETFL      ふつうに開いて F_SETFL で O_DSYNC: Linux は黙って無視する (F_GETFL にも出ず、書き残す)。
//                aios は変えられる (aios がえらんだちがい setfl-sync。その 2 行だけちがう)
// 1 行ずつ答え。DIR (既定 .) の下に作る
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/uio.h>
#include <unistd.h>

static const char *dir = ".";
static char path[4200];
static char buf[1 << 20];

static long dirty_kb(void) {
    FILE *f = fopen("/proc/meminfo", "r");
    char l[256];
    long v = -1;
    while (f && fgets(l, sizeof l, f))
        if (sscanf(l, "Dirty: %ld kB", &v) == 1)
            break;
    if (f)
        fclose(f);
    return v;
}

// how: 0 write、1 pwrite、2 writev、3 pwritev2 RWF_DSYNC
static void one(const char *what, int flags, int setfl, int how) {
    sync();
    unlink(path);
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC | flags, 0600);
    if (fd < 0) {
        printf("%s: open -> %s\n", what, strerrorname_np(errno));
        return;
    }
    int r = 0;
    if (setfl)
        r = fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | setfl);
    int fl = fcntl(fd, F_GETFL);
    long before = dirty_kb();
    struct iovec iov = {buf, sizeof buf};
    ssize_t n = how == 0 ? write(fd, buf, sizeof buf) : how == 1 ? pwrite(fd, buf, sizeof buf, 0) : how == 2 ? writev(fd, &iov, 1) : pwritev2(fd, &iov, 1, 0, RWF_DSYNC);
    long after = dirty_kb();
    close(fd);
    printf("%s: wrote %zd, left dirty %s", what, n, after - before > 512 ? "yes" : "no");
    if (setfl)
        printf(", F_SETFL %d, F_GETFL shows it %d", r, (fl & setfl) == setfl);
    printf("\n");
}

int main(int argc, char **argv) {
    if (argc > 1)
        dir = argv[1];
    setvbuf(stdout, NULL, _IONBF, 0);
    snprintf(path, sizeof path, "%s/.osync-%d", dir, getpid());
    memset(buf, 'x', sizeof buf);
    if (dirty_kb() < 0) {
        printf("no Dirty in /proc/meminfo\n");
        return 1;
    }
    one("plain write", 0, 0, 0);
    one("O_DSYNC write", O_DSYNC, 0, 0);
    one("O_DSYNC pwrite", O_DSYNC, 0, 1);
    one("O_DSYNC writev", O_DSYNC, 0, 2);
    one("O_SYNC write", O_SYNC, 0, 0);
    one("RWF_DSYNC pwritev2", 0, 0, 3);
    one("F_SETFL O_DSYNC write", 0, O_DSYNC, 0);
    one("F_SETFL O_SYNC write", 0, O_SYNC, 0);
    unlink(path);
    return 0;
}
