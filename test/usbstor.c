// USB のストレージ (Linux の drivers/usb/storage の Bulk-Only Transport と drivers/scsi の sd): ディスクが出てくるのを
// 待ち (Linux の usb-storage は数えてから 1 秒待って SCSI の装置を探す: delay_use)、
//   usbstor       /dev/sdX、/proc/partitions、ブロック装置の ioctl (大きさ、セクタ、geometry) と読み書き (終わりの
//                 セクタに書いて読みもどす)、区画の FAT をマウントして中を読む
//   usbstor sys   /sys/block と /sys/class/block の sdX (ディスクと区画の中、queue/ も。stat と SCSI の数、
//                 diskseq と bdi の max_bytes は名前だけ、uevent の DISKSEQ は N)、bdi (8:0)、/sys/bus/scsi の
//                 ならびと装置 (H:C:T:L と hostN、targetH:C:T)、/sys/class の scsi_host、scsi_device、scsi_disk、
//                 bsg、/sys/dev/block の 8:N、USB の口のドライバ (usb-storage)
// ディスクは build/usbstick.img (16 MiB、MBR の区画 1 つに FAT。署名も --invariant も決めてあるので、いつ作っても同じ):
//   truncate -s 16M build/usbstick.img && printf 'label-id: 0x5e1f0001\n2048,,0c\n' | sfdisk -q build/usbstick.img &&
//   mkfs.vfat --invariant -i 5e1f0001 -n STICK --offset 2048 build/usbstick.img 15360 &&
//   printf 'hello from usb\n' > /tmp/hello.txt && touch -d '2026-01-02 03:04:06 UTC' /tmp/hello.txt &&
//   TZ=UTC mcopy -m -i build/usbstick.img@@1048576 /tmp/hello.txt ::/hello.txt
// aios は test/ldiff.sh --root usbstor (AIOS_QEMU_ARGS='-device qemu-xhci -drive
// if=none,id=stick,format=raw,snapshot=on,file=build/usbstick.img -device usb-storage,drive=stick'、modprobe
// usb-storage のあと)、Linux は test/linux-vm.sh rootexec に同じ LINUX_QEMU_ARGS で
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/fs.h>
#include <linux/hdreg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>

static int cmp(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

static int names(const char *dir, char **out, int max) {
  DIR *d = opendir(dir);
  if (!d)
    return -1;
  int n = 0;
  struct dirent *e;
  while ((e = readdir(d)) && n < max)
    if (strcmp(e->d_name, ".") && strcmp(e->d_name, ".."))
      out[n++] = strdup(e->d_name);
  closedir(d);
  qsort(out, n, sizeof(char *), cmp);
  return n;
}

static void content(const char *p, int ind) {
  int fd = open(p, O_RDONLY);
  if (fd < 0) {
    printf("%*s  = %s\n", ind, "", strerror(errno));
    return;
  }
  static unsigned char b[8192];
  ssize_t n = 0, r = 0;
  while (n < (ssize_t)sizeof b && (r = read(fd, b + n, sizeof b - n)) > 0)
    n += r;
  int err = r < 0 ? errno : 0;
  close(fd);
  if (err && !n) {
    printf("%*s  = %s\n", ind, "", strerror(err));
    return;
  }
  printf("%*s  = \"", ind, "");
  for (ssize_t i = 0; i < n && i < 2048; i++)
    if (i >= 8 && !memcmp(b + i - 8, "DISKSEQ=", 8) && b[i] >= '0' && b[i] <= '9') {
      // ディスクの通し番号は、それまでに足したディスクの数 (Linux の loop も) で変わるので N に
      while (i + 1 < n && b[i + 1] >= '0' && b[i + 1] <= '9')
        i++;
      putchar('N');
    } else if (b[i] == '\n')
      printf("\\n");
    else if (b[i] >= 0x20 && b[i] < 0x7f)
      putchar(b[i]);
    else
      printf("\\x%02x", b[i]);
  printf("\"\n");
}

// 中身が時間や Linux の出したコマンドの数で変わるもの (読み書きの数と ms、SCSI のコマンドの数)、ディスクの通し番号、
// bdi の max_bytes (書き出しを待つページの上限から: メモリの空きで変わる)
static int volatile_name(const char *n) {
  return !strcmp(n, "stat") || !strcmp(n, "iodone_cnt") || !strcmp(n, "iorequest_cnt") || !strcmp(n, "ioerr_cnt") ||
         !strcmp(n, "diskseq") || !strcmp(n, "max_bytes");
}

// ディレクトリの中 (ファイルは中身も。ディレクトリは名前だけ、sub が 0 より大きいあいだは中も。power/ はたどらない)
static void list(const char *dir, int ind, int sub) {
  char *n[256];
  int k = names(dir, n, 256);
  if (k < 0) {
    printf("%*s%s: %s\n", ind, "", dir, strerror(errno));
    return;
  }
  for (int i = 0; i < k; i++) {
    char p[PATH_MAX];
    snprintf(p, sizeof p, "%s/%s", dir, n[i]);
    struct stat st;
    if (lstat(p, &st) < 0) {
      printf("%*s%s: %s\n", ind, "", n[i], strerror(errno));
    } else if (S_ISLNK(st.st_mode)) {
      char t[PATH_MAX] = {0};
      readlink(p, t, sizeof t - 1);
      printf("%*s%s -> %s\n", ind, "", n[i], t);
    } else if (S_ISDIR(st.st_mode)) {
      printf("%*s%s/ %o\n", ind, "", n[i], st.st_mode & 07777);
      if (sub > 0 && strcmp(n[i], "power"))
        list(p, ind + 2, sub - 1);
    } else {
      printf("%*s%s %o\n", ind, "", n[i], st.st_mode & 07777);
      if ((st.st_mode & 0444) && !volatile_name(n[i]))
        content(p, ind);
    }
    free(n[i]);
  }
}

// リンクをたどった先を出して、その中を
static void at(const char *what, const char *p, int sub) {
  char real[PATH_MAX];
  if (!realpath(p, real)) {
    printf("%s: %s\n", what, strerror(errno));
    return;
  }
  printf("%s at %s\n", what, real);
  list(real, 2, sub);
}

static void res(const char *what, long r) {
  if (r < 0)
    printf("  %s = %s\n", what, strerror(errno));
  else
    printf("  %s = %ld\n", what, r);
}

// FNV-1a (読んだセクタが同じか)
static uint32_t fnv(const unsigned char *b, size_t n) {
  uint32_t h = 2166136261u;
  for (size_t i = 0; i < n; i++)
    h = (h ^ b[i]) * 16777619u;
  return h;
}

static void blockdev(const char *p) {
  struct stat st;
  if (stat(p, &st) < 0) {
    printf("%s: %s\n", p, strerror(errno));
    return;
  }
  printf("%s %s %o %u:%u\n", p, S_ISBLK(st.st_mode) ? "block" : "other", st.st_mode & 07777, major(st.st_rdev), minor(st.st_rdev));
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  int sys = argc > 1 && !strcmp(argv[1], "sys");
  // ディスクと区画が出てくるのを待つ (/sys/class/block の数が 1.5 秒かわらなくなるまで。sda が出てから。20 秒まで)
  for (int last = -2, same = 0, t = 0; (same < 3 || access("/sys/block/sda", F_OK)) && t < 40; t++) {
    char *n[256];
    int c = names("/sys/class/block", n, 256);
    for (int i = 0; i < c; i++)
      free(n[i]);
    same = c == last ? same + 1 : 0;
    last = c;
    usleep(500000);
  }
  if (!sys)
    goto dev;
  // /sys/block の sd (ほかのディスクは機械ごとにちがう)
  printf("/sys/block (sd):\n");
  {
    char *n[256];
    int k = names("/sys/block", n, 256);
    for (int i = 0; i < k; i++) {
      if (!strncmp(n[i], "sd", 2)) {
        char p[PATH_MAX], t[PATH_MAX] = {0};
        snprintf(p, sizeof p, "/sys/block/%s", n[i]);
        readlink(p, t, sizeof t - 1);
        printf("  %s -> %s\n", n[i], t);
      }
      free(n[i]);
    }
  }
  at("sda", "/sys/block/sda", 1);
  at("sda1", "/sys/class/block/sda1", 1);
  at("bdi", "/sys/block/sda/bdi", 0);
  printf("/sys/bus/scsi:\n");
  list("/sys/bus/scsi", 2, 2);
  at("0:0:0:0", "/sys/bus/scsi/devices/0:0:0:0", 1);
  at("target0:0:0", "/sys/bus/scsi/devices/target0:0:0", 0);
  at("host0", "/sys/bus/scsi/devices/host0", 0);
  const char *cls[] = {"scsi_host", "scsi_device", "scsi_disk", "scsi_generic", "bsg"};
  for (unsigned i = 0; i < sizeof cls / sizeof *cls; i++) {
    char p[PATH_MAX];
    snprintf(p, sizeof p, "/sys/class/%s", cls[i]);
    printf("%s:\n", p);
    list(p, 2, 0);
    char *n[64];
    int k = names(p, n, 64);
    for (int j = 0; j < k; j++) {
      char q[PATH_MAX];
      snprintf(q, sizeof q, "%s/%s", p, n[j]);
      at(n[j], q, 0);
      free(n[j]);
    }
  }
  // USB の口とドライバ
  printf("/sys/bus/usb/drivers/usb-storage:\n");
  list("/sys/bus/usb/drivers/usb-storage", 2, 0);
  // /sys/dev/block の 8:N
  static char *c[4096];
  int k = names("/sys/dev/block", c, 4096);
  printf("/sys/dev/block (8:N):\n");
  for (int i = 0; i < k; i++) {
    if (!strncmp(c[i], "8:", 2)) {
      char p[PATH_MAX], t[PATH_MAX] = {0};
      snprintf(p, sizeof p, "/sys/dev/block/%s", c[i]);
      readlink(p, t, sizeof t - 1);
      printf("  %s -> %s\n", c[i], t);
    }
    free(c[i]);
  }
  return 0;
dev:
  blockdev("/dev/sda");
  blockdev("/dev/sda1");
  // /proc/partitions (見出しと sd だけ: 根のディスクは機械ごとにちがう)
  printf("/proc/partitions:\n");
  FILE *pf = fopen("/proc/partitions", "r");
  if (!pf) {
    printf("  = %s\n", strerror(errno));
  } else {
    char line[256];
    int first = 1;
    while (fgets(line, sizeof line, pf))
      if (first || strstr(line, " sd"))
        printf("  %s", line), first = 0;
    fclose(pf);
  }
  // ブロック装置の ioctl と読み書き
  int fd = open("/dev/sda", O_RDWR);
  if (fd < 0) {
    printf("open /dev/sda: %s\n", strerror(errno));
  } else {
    uint64_t size = 0;
    int ssz = 0, pbsz = 0, ro = -1;
    unsigned io = 0;
    long ra = -1;
    struct hd_geometry g = {0};
    long r = ioctl(fd, BLKGETSIZE64, &size);
    printf("  BLKGETSIZE64 = %s %llu\n", r < 0 ? strerror(errno) : "ok", (unsigned long long)size);
    r = ioctl(fd, BLKSSZGET, &ssz);
    printf("  BLKSSZGET = %s %d\n", r < 0 ? strerror(errno) : "ok", ssz);
    r = ioctl(fd, BLKPBSZGET, &pbsz);
    printf("  BLKPBSZGET = %s %d\n", r < 0 ? strerror(errno) : "ok", pbsz);
    r = ioctl(fd, BLKIOMIN, &io);
    printf("  BLKIOMIN = %s %u\n", r < 0 ? strerror(errno) : "ok", io);
    r = ioctl(fd, BLKROGET, &ro);
    printf("  BLKROGET = %s %d\n", r < 0 ? strerror(errno) : "ok", ro);
    r = ioctl(fd, BLKRAGET, &ra);
    printf("  BLKRAGET = %s %ld\n", r < 0 ? strerror(errno) : "ok", ra);
    r = ioctl(fd, HDIO_GETGEO, &g);
    printf("  HDIO_GETGEO = %s %u %u %u %lu\n", r < 0 ? strerror(errno) : "ok", g.heads, g.sectors, g.cylinders, g.start);
    static unsigned char b[65536], w[512];
    ssize_t n = pread(fd, b, 512, 0);
    printf("  read 0 = %zd %08x (%02x%02x)\n", n, n > 0 ? fnv(b, n) : 0, b[510], b[511]);
    n = pread(fd, b, sizeof b, 1048576);
    printf("  read 1 MiB + 64 KiB = %zd %08x\n", n, n > 0 ? fnv(b, n) : 0);
    for (int i = 0; i < 512; i++)
      w[i] = i * 7 + 3;
    n = pwrite(fd, w, 512, size - 512);
    printf("  write last = %zd\n", n);
    res("fsync", fsync(fd));
    n = pread(fd, b, 1024, size - 1024);
    printf("  read last 2 = %zd %08x %s\n", n, n > 0 ? fnv(b, n) : 0, n == 1024 && !memcmp(b + 512, w, 512) ? "same" : "differ");
    n = pread(fd, b, 512, size);
    printf("  read at end = %zd\n", n);
    close(fd);
  }
  // 区画の FAT
  mkdir("/mnt", 0755);
  if (mount("/dev/sda1", "/mnt", "vfat", MS_RDONLY, NULL) < 0) {
    printf("mount /dev/sda1: %s\n", strerror(errno));
  } else {
    printf("/mnt:\n");
    list("/mnt", 2, 0);
    struct stat st;
    if (stat("/mnt/hello.txt", &st) == 0)
      printf("  hello.txt size %lld mtime %lld nlink %lu uid %u gid %u blksize %ld blocks %lld\n", (long long)st.st_size,
             (long long)st.st_mtime, (unsigned long)st.st_nlink, st.st_uid, st.st_gid, (long)st.st_blksize, (long long)st.st_blocks);
    FILE *f = fopen("/proc/mounts", "r");
    char l[512];
    while (f && fgets(l, sizeof l, f))
      if (strstr(l, " /mnt "))
        printf("  /proc/mounts: %s", l);
    if (f)
      fclose(f);
    res("umount", umount("/mnt"));
  }
  return 0;
}
