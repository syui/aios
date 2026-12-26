// ルートのほかのディスク (USB の sda か、dd.dev= の名前のもの。ext4) を、本物のように使う: test/datadisk.py の中で /init として動く。カーネルの
// コマンドラインの名前の段を 1 つだけ:
//   use     マウントして、書いて、同期して、キャッシュを捨てて読む。スワップファイル。外して付けなおす
//   silent  ディスクがときどき 6 秒黙る: そのあいだ、ルートの ext4 とほかのことをする人が、いちばん長く待った時間
//   pull    同期したあとで引きぬかれる: 書きは EIO になり、外せて、ルートは動きつづける。さし直せば、同期したものがある
//   off     同期も umount もしないで、reboot(2) で電源を切る。その上の loop の ext4 も。off2 で、みなあることを確かめ、こんどは同期して
//           少しおいてから切る (loop の上のものをきれいに止める書きが、下のディスクのファイルの時刻を変える)
//   sysrq   off のかわりに、SysRq の u (みな読むだけに) と o で。外のディスクだけが、べつのマウントの namespace にもある
//   limit   箱 (cgroup) の io.max と io.stat が、このディスクにも効く: 速さはこのディスクだけ遅く、数はディスクごと。その上の loop の ext4 に
//           書いたものは、このディスクに 1 度だけ
//   cut     とちゅうで電源が切れる (外から)。cut2 で、もう 1 度マウントして、同期したと言ったものを確かめる
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/loop.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/swap.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int keep;
static char line[4096], b[1 << 20], r[1 << 20];
static int has(const char *w) { return strstr(line, w) != NULL; }
#define SAY(...) (printf("datadisk: " __VA_ARGS__), putchar('\n'), fflush(stdout))
static void need(int ok, const char *what) {
    if (!ok)
        SAY("WRONG %s: %s", what, strerror(errno));
}
#define NEED(e) need(e, #e)
static long ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}
static void fill(char *p, size_t n, unsigned k) {
    for (size_t i = 0; i + 4 <= n; i += 4)
        k = k * 1103515245 + 12345, memcpy(p + i, &k, 4);
}
/* 種 k の n バイトのファイル */
static int put(const char *p, size_t n, unsigned k, int sync) {
    int f = open(p, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644), bad = f < 0;
    for (size_t at = 0; !bad && at < n; at += sizeof b)
        fill(b, sizeof b, k + at), bad = write(f, b, n - at < sizeof b ? n - at : sizeof b) < 0;
    if (!bad && sync)
        bad = fsync(f) < 0;
    int e = errno;
    close(f), errno = e;
    return bad ? -1 : 0;
}
static int same(const char *p, size_t n, unsigned k) {
    int f = open(p, O_RDONLY | O_CLOEXEC), ok = f >= 0;
    struct stat s;
    ok = ok && fstat(f, &s) == 0 && s.st_size == (off_t)n;
    for (size_t at = 0; ok && at < n; at += sizeof b) {
        size_t m = n - at < sizeof b ? n - at : sizeof b;
        fill(b, sizeof b, k + at), ok = pread(f, r, m, at) == (ssize_t)m && !memcmp(b, r, m);
    }
    close(f);
    return ok;
}
static void drop(void) {
    int f = open("/proc/sys/vm/drop_caches", O_WRONLY | O_CLOEXEC);
    write(f, "3", 1), close(f);
}
static const char *dev(void) {
    static char d[16];
    char *w = strstr(line, "dd.dev=");
    if (w && sscanf(w, "dd.dev=%9s", d + 5) == 1)
        return memcpy(d, "/dev/", 5), d;
    for (int t = 0; t < 1500; t++, usleep(20000))
        for (char c = 'a'; c < 'e'; c++) {
            sprintf(d, "/dev/sd%c", c);
            int f = open(d, O_RDONLY | O_CLOEXEC);
            char x;
            if (f >= 0 && pread(f, &x, 1, 4096) == 1)
                return close(f), d;
            close(f);
        }
    SAY("WRONG no disk");
    return "/dev/sda";
}

static void use(void) {
    char p[64];
    NEED(mount(dev(), "/mnt", "ext4", 0, "") == 0);
    long t = ms();
    for (int i = 0; i < 400; i++)
        sprintf(p, "/mnt/f%d", i), NEED(put(p, 3000 + i * 37, i, i % 50 == 0) == 0);
    NEED(put("/mnt/big", 100 << 20, 77, 1) == 0);
    SAY("wrote 100 MiB and 400 files in %ld ms", ms() - t);
    sync(), drop(), t = ms();
    NEED(same("/mnt/big", 100 << 20, 77));
    SAY("read 100 MiB in %ld ms", ms() - t);
    for (int i = 0; i < 400; i++)
        sprintf(p, "/mnt/f%d", i), NEED(same(p, 3000 + i * 37, i));
    /* スワップファイル: 使っているあいだは外せない */
    int f = open("/mnt/swap", O_RDWR | O_CREAT | O_CLOEXEC, 0600);
    memset(b, 0, sizeof b);
    for (int i = 0; i < 32; i++)
        write(f, b, sizeof b);
    uint32_t h[3] = {1, (32 << 8) - 1, 0};
    pwrite(f, h, 12, 1024), pwrite(f, "SWAPSPACE2", 10, 4086), fsync(f), close(f);
    NEED(swapon("/mnt/swap", 0) == 0);
    NEED(umount("/mnt") == -1 && errno == EBUSY);
    NEED(mount(0, "/mnt", 0, MS_REMOUNT | MS_RDONLY, 0) == -1 && errno == EBUSY);
    size_t n = 24 << 20;
    char *m = mmap(0, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    fill(m, n, 5), madvise(m, n, MADV_PAGEOUT);
    char *w = malloc(n);
    fill(w, n, 5), NEED(!memcmp(m, w, n)), free(w), munmap(m, n);
    NEED(swapoff("/mnt/swap") == 0), NEED(unlink("/mnt/swap") == 0);
    NEED(umount("/mnt") == 0), NEED(mount(dev(), "/mnt", "ext4", MS_RDONLY, "") == 0);
    NEED(same("/mnt/big", 100 << 20, 77)), NEED(same("/mnt/f399", 3000 + 399 * 37, 399)), NEED(umount("/mnt") == 0);
}

static atomic_int stop;
static long worst[4], did[4];
static void *others(void *a) {
    long me = (long)a;
    char p[64];
    for (int i = 0; !stop; i++) {
        long t = ms();
        struct stat s;
        if (me == 0) { /* ルートの ext4 に作って、書いて、読んで、消す (同期はしない) */
            char x[5000];
            sprintf(p, "/r%d", i % 64);
            int f = open(p, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
            write(f, x, sizeof x), pread(f, x, sizeof x, 0), close(f), stat(p, &s), rename(p, "/rr"), unlink("/rr");
        } else if (me == 1) { /* ファイルにさわらない人 */
            int q[2];
            char x;
            pipe(q), write(q[1], "x", 1), read(q[0], &x, 1), close(q[0]), close(q[1]);
        } else if (me == 3) { /* ルートにたくさん書く (同期はしない。書き残しの上限に当たる) */
            static char x[1 << 20];
            sprintf(p, "/w%d", i % 8);
            int f = open(p, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
            for (int k = 0; k < 10; k++)
                write(f, x, sizeof x);
            close(f);
        } else { /* ルートの fsync */
            sprintf(p, "/s%d", i % 8), put(p, 4000, i, 1);
        }
        t = ms() - t;
        did[me]++;
        if (t > worst[me])
            worst[me] = t;
        usleep(2000);
    }
    return 0;
}
static void silent(void) {
    pthread_t t[4];
    char p[64];
    NEED(mount(dev(), "/mnt", "ext4", 0, "") == 0);
    for (long i = 0; i < 4; i++)
        pthread_create(&t[i], 0, others, (void *)i);
    long end = ms() + 40000;
    for (int i = 0; ms() < end; i++)
        sprintf(p, "/mnt/w%d", i % 20), NEED(put(p, 2 << 20, i, i % 3 == 0) == 0);
    stop = 1;
    for (int i = 0; i < 4; i++)
        pthread_join(t[i], 0);
    SAY("root files waited %ld ms, a pipe %ld ms, root fsync %ld ms, 10 MiB to root %ld ms (%ld times)", worst[0], worst[1], worst[2], worst[3], did[3]);
    int f = open("/proc/bkl", O_RDONLY | O_CLOEXEC);
    ssize_t n = read(f, r, sizeof r - 1);
    r[n > 0 ? n : 0] = 0, close(f);
    char *h = strstr(r, "眠らずに待った"), *e = h ? strchr(h, '\n') : 0;
    if (e)
        *e = 0, SAY("held: %s", h);
    NEED(umount("/mnt") == 0);
}

static void pull(void) {
    char p[64];
    NEED(mount(dev(), "/mnt", "ext4", 0, "") == 0);
    for (int i = 0; i < 20; i++)
        sprintf(p, "/mnt/kept%d", i), NEED(put(p, 50000, i, 1) == 0);
    int f = open("/mnt/open", O_RDWR | O_CREAT | O_CLOEXEC, 0644);
    write(f, "abc", 3);
    SAY("PULL");
    int st = access("/dev/sda", F_OK);
    for (int i = 0; i < 1500 && st == 0; i++)
        usleep(20000), st = access("/dev/sda", F_OK);
    NEED(st == -1);
    long t = ms();
    int e = 0;
    for (int i = 0; i < 50 && !e; i++)
        if (write(f, b, 100000) < 0 || fsync(f) < 0)
            e = errno;
    SAY("writing to it: %s after %ld ms", e ? strerror(e) : "no error", ms() - t);
    NEED(e == EIO || e == EROFS || e == ENODEV || e == ENXIO);
    close(f), t = ms();
    NEED(umount("/mnt") == 0);
    SAY("umount took %ld ms", ms() - t);
    NEED(put("/root-still-works", 100000, 9, 1) == 0 && same("/root-still-works", 100000, 9));
    SAY("PUSH");
    NEED(mount(dev(), "/mnt", "ext4", 0, "") == 0);
    for (int i = 0; i < 20; i++)
        sprintf(p, "/mnt/kept%d", i), NEED(same(p, 50000, i));
    NEED(put("/mnt/after", 100000, 3, 1) == 0), NEED(umount("/mnt") == 0);
}

/* n MiB のファイルを、loop につないだもの */
static const char *loop(const char *file) {
    static char d[32];
    int c = open("/dev/loop-control", O_RDWR | O_CLOEXEC), n = ioctl(c, LOOP_CTL_GET_FREE), f = open(file, O_RDWR | O_CLOEXEC);
    sprintf(d, "/dev/loop%d", n);
    int l = open(d, O_RDWR | O_CLOEXEC);
    NEED(ioctl(l, LOOP_SET_FD, f) == 0);
    struct loop_info64 i = {.lo_flags = LO_FLAGS_AUTOCLEAR};
    NEED(ioctl(l, LOOP_SET_STATUS64, &i) == 0);
    keep = l;
    return close(c), close(f), d;
}
static void off(int again) {
    char p[64];
    struct statfs s;
    mkdir("/in", 0755);
    NEED(mount(dev(), "/mnt", "ext4", 0, "") == 0);
    if (has("dd.sysrq")) {
        int p[2];
        char c;
        pipe(p);
        if (fork() == 0)
            NEED(unshare(CLONE_NEWNS) == 0), write(p[1], "", 1), pause();
        read(p[0], &c, 1);
    }
    NEED(mount(loop("/mnt/inner.img"), "/in", "ext4", 0, "") == 0), close(keep);
    for (int i = 0; i < 100; i++) {
        sprintf(p, "/mnt/o%d", i), NEED(again ? same(p, 20000 + i, i) : put(p, 20000 + i, i, 0) == 0);
        sprintf(p, "/in/o%d", i), NEED(again ? same(p, 20000 + i, i) : put(p, 20000 + i, i, 0) == 0);
    }
    NEED(statfs("/in", &s) == 0);
    if (again)
        sync(), usleep(50000);
}
static void sysrq(void) {
    struct statfs s = {0};
    off(0);
    int f = open("/proc/sysrq-trigger", O_WRONLY | O_CLOEXEC);
    NEED(write(f, "u", 1) == 1);
    for (const char *const *d = (const char *const[]){"/in", "/mnt", "/", NULL}; *d; d++)
        for (long end = ms() + 20000; statfs(*d, &s) == 0 && !(s.f_flags & 1);)
            if (ms() > end) {
                SAY("WRONG %s is not read-only", *d);
                break;
            } else
                usleep(10000);
    SAY("done"), write(f, "o", 1);
    pause();
}

#define BOX "/cg/box/"
static int word(const char *p, const char *v) {
    int f = open(p, O_WRONLY | O_CLOEXEC), bad = f < 0 || write(f, v, strlen(v)) < 0;
    close(f);
    return bad;
}
/* 箱の io.stat の、ディスク d の行の key (MiB) */
static double told(dev_t d, const char *key) {
    char t[4096] = "", w[32], *l, *k;
    int f = open(BOX "io.stat", O_RDONLY | O_CLOEXEC);
    read(f, t, sizeof t - 1), close(f);
    sprintf(w, "%u:%u ", major(d), minor(d));
    for (l = t; l && strncmp(l, w, strlen(w)); l = strchr(l, '\n'), l += l != NULL)
        ;
    char *e = l ? strchr(l, '\n') : NULL;
    k = l ? strstr(l, key) : NULL;
    return k && k < e ? atof(k + strlen(key)) / (1 << 20) : -1;
}
/* 箱の中 (in) か外で、ファイルを書く (n MiB)、読む。かかった ms */
static long timed(int in, const char *p, int n, int rd) {
    long t = ms();
    int st;
    if (fork() == 0) {
        if (in && word(BOX "cgroup.procs", "0"))
            _exit(1);
        _exit(rd ? !same(p, (size_t)n << 20, 5) : put(p, (size_t)n << 20, 5, 0) != 0);
    }
    wait(&st);
    NEED(st == 0);
    return ms() - t;
}
static void limit(void) {
    struct stat data, root;
    char t[256], g[256] = "", p[64];
    mkdir("/cg", 0755), mkdir("/in", 0755);
    NEED(mount("c", "/cg", "cgroup2", 0, 0) == 0), NEED(!word("/cg/cgroup.subtree_control", "+io +memory"));
    NEED(mkdir("/cg/box", 0755) == 0);
    NEED(stat(dev(), &data) == 0), NEED(stat("/", &root) == 0);
    NEED(mount(dev(), "/mnt", "ext4", 0, "") == 0);
    /* 道からディスクの番号をさがす道具 (aibox の --device-write-bps) は、/sys/dev/block を見る */
    sprintf(p, "/sys/dev/block/%u:%u/dev", major(data.st_rdev), minor(data.st_rdev)), NEED(access(p, R_OK) == 0);
    sprintf(t, "%u:%u rbps=33554432 wbps=16777216 riops=max wiops=max\n", major(data.st_rdev), minor(data.st_rdev));
    NEED(!word(BOX "io.max", t));
    int f = open(BOX "io.max", O_RDONLY | O_CLOEXEC);
    read(f, g, sizeof g - 1), close(f);
    if (strcmp(g, t))
        SAY("WRONG io.max is %s", g);
    long a = timed(1, "/mnt/a", 32, 0), o = timed(1, "/a", 32, 0), out = timed(0, "/mnt/b", 32, 0);
    sync(), drop();
    long rd = timed(1, "/mnt/a", 32, 1), rr = timed(1, "/a", 32, 1);
    SAY("32 MiB at 16 MiB/s took %ld ms (to root %ld, outside the box %ld), at 32 MiB/s to read %ld ms (from root %ld)", a, o, out, rd, rr);
    NEED(a > 1600 && a < 4000), NEED(o < 1000), NEED(out < 1000), NEED(rd > 800 && rd < 3000), NEED(rr < 700);
    double w = told(data.st_rdev, "wbytes="), r0 = told(root.st_dev, "wbytes=");
    SAY("told: %.1f MiB written, %.1f read; root %.1f, %.1f", w, told(data.st_rdev, "rbytes="), r0, told(root.st_dev, "rbytes="));
    NEED(w > 31.9 && w < 36), NEED(r0 > 31.9 && r0 < 36);
    NEED(told(data.st_rdev, "rbytes=") > 31.9 && told(root.st_dev, "rbytes=") > 31.9);
    NEED(mount(loop("/mnt/inner.img"), "/in", "ext4", 0, "") == 0), close(keep);
    a = timed(1, "/in/a", 16, 0), sync();
    w = told(data.st_rdev, "wbytes=") - w, r0 = told(root.st_dev, "wbytes=") - r0;
    SAY("16 MiB to the loop on it took %ld ms, told %.1f (root %.1f)", a, w, r0);
    NEED(a > 700 && a < 3000), NEED(w > 15.9 && w < 20), NEED(r0 < 1);
    NEED(umount("/in") == 0), NEED(umount("/mnt") == 0), NEED(rmdir("/cg/box") == 0);
}

static void cut(void) {
    char p[64];
    NEED(mount(dev(), "/mnt", "ext4", 0, "") == 0);
    mkdir("/mnt/c", 0755);
    for (int i = 0;; i++) {
        sprintf(p, "/mnt/c/%d", i), NEED(put(p, 1000 + i * 1777 % 200000, i, 1) == 0);
        printf("synced %d\n", i), fflush(stdout);
        if (i % 5 == 4)
            sprintf(p, "/mnt/c/%d", i - 3), unlink(p), sprintf(p, "/mnt/c/%d", i - 2), rename(p, "/mnt/c/moved");
    }
}
static void cut2(void) {
    int n = atoi(strstr(line, "upto=") + 5), miss = 0;
    char p[64];
    NEED(mount(dev(), "/mnt", "ext4", 0, "") == 0);
    /* 消したり動かしたりしなかったもの */
    for (int i = 0; i <= n; i++)
        if (i % 5 != 1 && i % 5 != 2)
            sprintf(p, "/mnt/c/%d", i), miss += !same(p, 1000 + i * 1777 % 200000, i);
    if (miss)
        SAY("WRONG %d of %d synced files are missing", miss, n + 1);
    NEED(put("/mnt/after", 100000, 3, 1) == 0), NEED(umount("/mnt") == 0);
}

int main(void) {
    mkdir("/proc", 0755), mount("p", "/proc", "proc", 0, 0), mount("d", "/dev", "devtmpfs", 0, 0), mount("s", "/sys", "sysfs", 0, 0);
    int f = open("/proc/cmdline", O_RDONLY);
    read(f, line, sizeof line - 1), close(f);
    mkdir("/mnt", 0755);
    /* ルートが USB でなければ、だれかが modprobe するまで USB は動かない (いつもは aiosd) */
    syscall(SYS_init_module, "aios-module usb_storage", 23, "");
    has("dd.use") ? use() : has("dd.silent") ? silent() : has("dd.pull") ? pull() : has("dd.limit") ? limit() : has("dd.sysrq") ? sysrq() : has("dd.off") ? off(has("dd.off2")) : has("dd.cut2") ? cut2() : cut();
    SAY("done");
    reboot(RB_POWER_OFF);
    pause();
}
