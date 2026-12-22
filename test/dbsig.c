// test/dbsig.py の中の側 (静的なものを /init に): eth0 を 10.0.2.15 にして、/conf/N を順に /etc/aipkg.conf に置いて
// aipkg -Sy を動かし、"== N"、出力、"-- rust.db の sha のかわりの中身の頭" を出す
#include <arpa/inet.h>
#include <fcntl.h>
#include <net/if.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

int main(void) {
    mount("proc", "/proc", "proc", 0, 0);
    mount("dev", "/dev", "devtmpfs", 0, 0);
    int c = open("/dev/console", O_RDWR);
    dup2(c, 0); dup2(c, 1); dup2(c, 2);
    setvbuf(stdout, 0, _IONBF, 0);
    struct ifreq r = {.ifr_name = "eth0"};
    struct sockaddr_in *a = (void *)&r.ifr_addr;
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    a->sin_family = AF_INET;
    inet_pton(AF_INET, "10.0.2.15", &a->sin_addr);
    ioctl(s, SIOCSIFADDR, &r);
    inet_pton(AF_INET, "255.255.255.0", &a->sin_addr);
    ioctl(s, SIOCSIFNETMASK, &r);
    r.ifr_flags = IFF_UP | IFF_RUNNING;
    ioctl(s, SIOCSIFFLAGS, &r);
    for (int i = 0;; i++) {
        char p[64], b[4096];
        snprintf(p, sizeof p, "/conf/%d", i);
        int in = open(p, O_RDONLY);
        if (in < 0) break;
        int out = open("/etc/aipkg.conf", O_WRONLY | O_CREAT | O_TRUNC, 0644), n = read(in, b, sizeof b);
        (void)!write(out, b, n);
        close(in);
        close(out);
        printf("== %d\n", i);
        int q = fork();
        if (!q) {
            execl("/aipkg", "aipkg", "-Sy", (char *)0);
            _exit(127);
        }
        waitpid(q, 0, 0);
        int f = open("/var/lib/aipkg/sync/rust.db", O_RDONLY);
        n = f < 0 ? 0 : read(f, b, 20);
        close(f);
        printf("-- %.*s sig %d\n", n < 0 ? 0 : n, b, !access("/var/lib/aipkg/sync/rust.db.sig", F_OK));
    }
    puts("dbsig: done");
    sync();
    reboot(RB_POWER_OFF);
}
