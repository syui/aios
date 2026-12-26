// test/badext.c と test/goodext.py の像を、ルートでなく 2 つめのディスクに (AIOS_SECOND=1): 小さなルートの /init。
// second=DEV の ext4 をマウントして chroot し、その /init (badext.c) を動かし、終わったら外す
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/wait.h>
#include <unistd.h>

int main(void) {
    static char l[4096], dev[64] = "/dev/";
    setvbuf(stdout, 0, _IOLBF, 0);
    mount("proc", "/proc", "proc", 0, 0);
    int c = open("/proc/cmdline", O_RDONLY);
    l[read(c, l, 4000) & 4095] = 0, close(c);
    char *p = strstr(l, "second=");
    if (p) sscanf(p, "second=%50[a-z0-9]", dev + 5);
    for (int i = 0; i < 100 && access(dev, F_OK); i++) usleep(50000);
    if (mount(dev, "/m", "ext4", 0, "")) {
        printf("second: mount %s: %s\n", dev, strerror(errno));
        printf("no root\n");
    } else {
        pid_t k = fork();
        if (!k) {
            if (chroot("/m") || chdir("/")) _exit(1);
            char *av[] = {"/init", 0}, *ev[] = {"SECOND=1", 0};
            execve("/init", av, ev);
            printf("second: cannot exec: %s\n", strerror(errno));
            _exit(2);
        }
        int st;
        while (wait(&st) != k);
        // (badext.c は中に /proc をマウントする。2 度)
        while (!umount("/m/proc"));
        int r = 0;
        for (int i = 0; i < 100 && (r = umount("/m")) && errno == EBUSY; i++) usleep(20000);
        printf("second: umount: %s\n", r ? strerror(errno) : "ok");
        for (FILE *m = r ? fopen("/proc/self/mountinfo", "r") : 0; m && fgets(l, sizeof l, m);) printf("second:   %s", l);
        int f = -1;
        for (int i = 0; i < 100 && (f = open(dev, O_RDONLY | O_EXCL)) < 0; i++) usleep(20000);
        printf("second: the disk is %s\n", f < 0 ? "still in use" : "free");
    }
    reboot(RB_POWER_OFF);
    for (;;) pause();
}
