// fanotify のテスト (root で: test/ldiff.sh --root fanotify @home /tmp)。fd で知らせる (FAN_CLASS_NOTIF) ところ:
//   fanotify_init と fanotify_mark のエラー、/proc/PID/fdinfo、inode・ディレクトリ (FAN_EVENT_ON_CHILD、FAN_ONDIR)・
//   マウント・ファイルシステムの印、できごと (OPEN、ACCESS、MODIFY、CLOSE_WRITE、CLOSE_NOWRITE) とまとめかた (同じ
//   プロセスの同じファイルなら、読まれていないものに足す)、知らせの fd (開きかた、それ自身はできごとを出さない)、
//   無視する印 (FAN_MARK_IGNORED_MASK、FAN_MARK_IGNORE、書くと消える、SURV_MODIFY)、あふれ (max_queued_events)、
//   read・poll・FIONREAD・write。許しを待つできごと (FAN_CLASS_CONTENT と PRE_CONTENT: OPEN_PERM、ACCESS_PERM、
//   OPEN_EXEC_PERM、答え (FAN_ALLOW、FAN_DENY、errno)、待つあいだのシグナル、kill、グループを閉じる、グループの順、
//   開いたときに許しを待つグループがなかった口)。exec で開いたもの (OPEN | OPEN_EXEC、exec の中の読みの ACCESS と
//   ACCESS_PERM、閉じるとき: #! のスクリプト、ELF でないもの、AT_EXECVE_CHECK、O_CLOEXEC の口との順は inotify で)。
//   O_TMPFILE で開いたもの (OPEN_PERM、OPEN、名前 #番号、linkat のあと)。mmap で写したものの閉じる (写しを外したとき:
//   munmap、上に写す、fork した子、終わる。inotify と flock も)。
//   FID で知らせるグループ (FAN_REPORT_FID、DIR_FID、NAME、TARGET_FID: 作る、
//   消す、名前を変える (FAN_RENAME)、属性、DELETE_SELF、MOVE_SELF、親と名前、まとめかた、ファイルシステムの印)。
//   マウントの知らせ (FAN_REPORT_MNT と FAN_MARK_MNTNS: mount、bind、rbind、move、umount、lazy umount、ほかの namespace)。
//   中身の前の許し (FAN_PRE_ACCESS: 読む・書く・切りつめる・写すの range、印の前に開いた口、errno をつけて許さない)
// 出すのは決まった行だけ (inode の番号や pid はそのまま出さない)。引数はためすディレクトリ (それぞれ同じことをする)
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/fanotify.h>
#include <sys/inotify.h>
#include <sys/mount.h>
#include <sched.h>
#include <sys/ioctl.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/sendfile.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/vfs.h>
#include <sys/wait.h>
#include <dirent.h>
#include <signal.h>
#include <unistd.h>

#ifndef FAN_REPORT_FD_ERROR
#define FAN_REPORT_FD_ERROR 0x00002000
#endif
#ifndef FAN_REPORT_MNT
#define FAN_REPORT_MNT 0x00004000
#endif
#ifndef FAN_MARK_MNTNS
#define FAN_MARK_MNTNS 0x00000110
#endif
#ifndef FAN_PRE_ACCESS
#define FAN_PRE_ACCESS 0x00100000
#endif
#ifndef FAN_MNT_ATTACH
#define FAN_MNT_ATTACH 0x01000000
#endif
#ifndef FAN_MNT_DETACH
#define FAN_MNT_DETACH 0x02000000
#endif
#ifndef FAN_EVENT_INFO_TYPE_MNT
#define FAN_EVENT_INFO_TYPE_MNT 7
#endif
#ifndef FAN_EVENT_INFO_TYPE_RANGE
#define FAN_EVENT_INFO_TYPE_RANGE 6
#endif
#ifndef STATX_MNT_ID_UNIQUE
#define STATX_MNT_ID_UNIQUE 0x00004000U
#endif
#ifndef FAN_RENAME
#define FAN_RENAME 0x10000000
#endif
#ifndef FAN_REPORT_TARGET_FID
#define FAN_REPORT_TARGET_FID 0x00001000
#endif
#ifndef AT_HANDLE_FID
#define AT_HANDLE_FID 0x200
#endif
#ifndef AT_EXECVE_CHECK
#define AT_EXECVE_CHECK 0x10000
#endif

static char dir[256];
static pid_t child_pid;

static const char *err(long r) {
    static char b[64];
    if (r >= 0) {
        snprintf(b, sizeof b, "%ld", r);
        return b;
    }
    switch (errno) {
    case EINVAL: return "EINVAL";
    case EPERM: return "EPERM";
    case EBADF: return "EBADF";
    case ENOENT: return "ENOENT";
    case ENOTDIR: return "ENOTDIR";
    case EEXIST: return "EEXIST";
    case EISDIR: return "EISDIR";
    case EAGAIN: return "EAGAIN";
    case EMFILE: return "EMFILE";
    case ENOSPC: return "ENOSPC";
    case EACCES: return "EACCES";
    case ESPIPE: return "ESPIPE";
    case ENOSYS: return "ENOSYS";
    case EOPNOTSUPP: return "EOPNOTSUPP";
    case ENOTTY: return "ENOTTY";
    default: snprintf(b, sizeof b, "errno %d", errno); return b;
    }
}

static void maskstr(char *o, size_t n, uint64_t m) {
    static const struct { uint64_t b; const char *s; } names[] = {
        {FAN_ACCESS, "ACCESS"}, {FAN_MODIFY, "MODIFY"}, {FAN_ATTRIB, "ATTRIB"}, {FAN_CLOSE_WRITE, "CLOSE_WRITE"},
        {FAN_CLOSE_NOWRITE, "CLOSE_NOWRITE"}, {FAN_OPEN, "OPEN"}, {FAN_MOVED_FROM, "MOVED_FROM"}, {FAN_MOVED_TO, "MOVED_TO"},
        {FAN_CREATE, "CREATE"}, {FAN_DELETE, "DELETE"}, {FAN_DELETE_SELF, "DELETE_SELF"}, {FAN_MOVE_SELF, "MOVE_SELF"},
        {FAN_OPEN_EXEC, "OPEN_EXEC"}, {FAN_Q_OVERFLOW, "Q_OVERFLOW"}, {FAN_OPEN_PERM, "OPEN_PERM"},
        {FAN_ACCESS_PERM, "ACCESS_PERM"}, {FAN_OPEN_EXEC_PERM, "OPEN_EXEC_PERM"}, {FAN_EVENT_ON_CHILD, "ON_CHILD"},
        {FAN_RENAME, "RENAME"}, {FAN_ONDIR, "ONDIR"}, {FAN_MNT_ATTACH, "MNT_ATTACH"}, {FAN_MNT_DETACH, "MNT_DETACH"},
        {FAN_PRE_ACCESS, "PRE_ACCESS"},
    };
    o[0] = 0;
    for (size_t i = 0; i < sizeof names / sizeof names[0]; i++)
        if (m & names[i].b) {
            snprintf(o + strlen(o), n - strlen(o), "%s%s", o[0] ? "|" : "", names[i].s);
            m &= ~names[i].b;
        }
    if (m)
        snprintf(o + strlen(o), n - strlen(o), "%s0x%llx", o[0] ? "|" : "", (unsigned long long)m);
    if (!o[0])
        snprintf(o, n, "0");
}

// fd のパスを、ためすディレクトリからの名前で
static void fdpath(char *o, size_t n, int fd) {
    char l[64], p[512];
    snprintf(l, sizeof l, "/proc/self/fd/%d", fd);
    ssize_t k = readlink(l, p, sizeof p - 1);
    if (k < 0) {
        snprintf(o, n, "?%s", err(-1));
        return;
    }
    p[k] = 0;
    // O_TMPFILE のもの (#番号 (deleted)) の番号は出さない
    char *h = strstr(p, "/#");
    if (h && h[2] >= '0' && h[2] <= '9') {
        char *e = h + 2;
        while (*e >= '0' && *e <= '9')
            e++;
        memmove(h + 3, e, strlen(e) + 1);
        h[2] = 'N';
    }
    size_t dl = strlen(dir);
    if (!strncmp(p, dir, dl) && (p[dl] == '/' || !p[dl]))
        snprintf(o, n, "@%s", p + dl);
    else
        snprintf(o, n, "%s", p);
}

static int outside(int fd) {
    char p[300];
    fdpath(p, sizeof p, fd);
    return p[0] != '@';
}

// たまっているできごとを読んで、1 行に (fan は O_NONBLOCK)。fd は閉じる。filter ならためすディレクトリの外のものは捨てる
static void drain_f(int fan, const char *label, int filter) {
    char out[4000], buf[8192];
    out[0] = 0;
    int k = 0;
    for (;;) {
        ssize_t n = read(fan, buf, sizeof buf);
        if (n <= 0)
            break;
        struct fanotify_event_metadata *m = (void *)buf;
        for (; FAN_EVENT_OK(m, n); m = FAN_EVENT_NEXT(m, n)) {
            char ms[200], ps[300];
            if (m->fd >= 0 && filter && outside(m->fd)) {
                close(m->fd);
                continue;
            }
            maskstr(ms, sizeof ms, m->mask);
            if (m->fd >= 0) {
                fdpath(ps, sizeof ps, m->fd);
                close(m->fd);
            } else if (m->fd == FAN_NOFD)
                snprintf(ps, sizeof ps, "nofd");
            else
                snprintf(ps, sizeof ps, "fd%d", m->fd);
            const char *who = m->pid == getpid() ? "self" : m->pid == child_pid && child_pid ? "child" : m->pid == 0 ? "0" : "other";
            if (k++ < 12)
                snprintf(out + strlen(out), sizeof out - strlen(out), "%s[%s %s %s len=%u v=%u ml=%u]", out[0] ? " " : "", ms,
                         who, ps, m->event_len, m->vers, m->metadata_len);
        }
    }
    if (k > 12)
        snprintf(out + strlen(out), sizeof out - strlen(out), " ... (%d)", k);
    printf("%s: %s\n", label, out[0] ? out : "none");
}

static void drain(int fan, const char *label) {
    drain_f(fan, label, 0);
}

static int fan_init(unsigned flags, unsigned ef) {
    return (int)syscall(SYS_fanotify_init, flags, ef);
}

static long fan_mark(int fan, unsigned flags, uint64_t mask, int dfd, const char *path) {
    return syscall(SYS_fanotify_mark, fan, flags, mask, dfd, path);
}

static void path(char *o, const char *name) {
    snprintf(o, 300, "%s/%s", dir, name);
}

static void touch(const char *name) {
    char p[300];
    path(p, name);
    int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd >= 0) {
        write(fd, "hello", 5);
        close(fd);
    }
}

static void open_close(const char *name, int flags) {
    char p[300];
    path(p, name);
    int fd = open(p, flags);
    if (fd >= 0)
        close(fd);
}

static void read_file(const char *name) {
    char p[300], b[16];
    path(p, name);
    int fd = open(p, O_RDONLY);
    if (fd >= 0) {
        read(fd, b, sizeof b);
        close(fd);
    }
}

// 子に open して閉じさせる
static void child_open(const char *name, int flags) {
    pid_t p = fork();
    if (p == 0) {
        open_close(name, flags);
        _exit(0);
    }
    child_pid = p;
    waitpid(p, NULL, 0);
}

// fdinfo の fanotify の行 (ino、sdev、mnt_id と file handle はのぞく)
static void fdinfo(int fan, const char *label) {
    char p[64], line[512], out[2000];
    out[0] = 0;
    snprintf(p, sizeof p, "/proc/self/fdinfo/%d", fan);
    FILE *f = fopen(p, "r");
    if (!f) {
        printf("%s: fdinfo %s\n", label, err(-1));
        return;
    }
    while (fgets(line, sizeof line, f)) {
        if (strncmp(line, "fanotify ", 9))
            continue;
        line[strcspn(line, "\n")] = 0;
        char keep[512] = "";
        char *save, *t = strtok_r(line + 9, " ", &save);
        const char *kind = "?";
        for (; t; t = strtok_r(NULL, " ", &save)) {
            if (!strncmp(t, "ino:", 4))
                kind = "inode";
            else if (!strncmp(t, "mnt_id:", 7))
                kind = "mount";
            else if (!strncmp(t, "mnt_ns:", 7))
                kind = "mntns";
            else if (!strncmp(t, "sdev:", 5)) {
                if (!strcmp(kind, "?"))
                    kind = "sb";
            } else if (!strncmp(t, "flags:", 6) || !strncmp(t, "event-flags:", 12) || !strncmp(t, "mflags:", 7) ||
                       !strncmp(t, "mask:", 5) || !strncmp(t, "ignored_mask:", 13))
                snprintf(keep + strlen(keep), sizeof keep - strlen(keep), " %s", t);
        }
        snprintf(out + strlen(out), sizeof out - strlen(out), "%s{%s%s}", out[0] ? " " : "", strstr(keep, "event-flags") ? "group" : kind, keep);
    }
    fclose(f);
    printf("%s: %s\n", label, out);
}

// 成功なら閉じて ok (fd の番号は Linux と aios で違うので出さない)
static const char *okc(int fd) {
    if (fd < 0)
        return err(fd);
    close(fd);
    return "ok";
}

static void errors(void) {
    // fanotify_init
    printf("init unknown flag: %s\n", err(fan_init(0x80000000, O_RDONLY)));
    printf("init class 0xc: %s\n", err(fan_init(0xc, O_RDONLY)));
    printf("init pidfd|tid: %s\n", okc(fan_init(FAN_REPORT_PIDFD | FAN_REPORT_TID, O_RDONLY)));
    printf("init accmode 3: %s\n", err(fan_init(0, 3)));
    printf("init event_f O_CREAT: %s\n", err(fan_init(0, O_RDONLY | O_CREAT)));
    printf("init event_f O_DIRECTORY: %s\n", err(fan_init(0, O_RDONLY | O_DIRECTORY)));
    printf("init name without dir_fid: %s\n", err(fan_init(FAN_REPORT_NAME, O_RDONLY)));
    printf("init fid|class_content: %s\n", err(fan_init(FAN_REPORT_FID | FAN_CLASS_CONTENT, O_RDONLY)));
    printf("init target_fid alone: %s\n", err(fan_init(FAN_REPORT_TARGET_FID | FAN_REPORT_DFID_NAME, O_RDONLY)));
    printf("init mnt|content: %s\n", err(fan_init(FAN_REPORT_MNT | FAN_CLASS_CONTENT, O_RDONLY)));
    printf("init mnt|fid: %s\n", err(fan_init(FAN_REPORT_MNT | FAN_REPORT_FID, O_RDONLY)));
    // ふつうのものの形
    int fan = fan_init(FAN_CLASS_NOTIF | FAN_NONBLOCK | FAN_CLOEXEC, O_RDONLY);
    char l[64], p[300];
    snprintf(l, sizeof l, "/proc/self/fd/%d", fan);
    ssize_t k = readlink(l, p, sizeof p - 1);
    p[k > 0 ? k : 0] = 0;
    printf("init ok: %s, F_GETFL 0x%x, F_GETFD %d\n", p, fcntl(fan, F_GETFL), fcntl(fan, F_GETFD));
    printf("lseek: %s\n", err(lseek(fan, 0, SEEK_CUR)));
    fdinfo(fan, "fdinfo empty");
    // fanotify_mark
    char f[300], d[300];
    path(f, "e-file");
    path(d, "e-dir");
    touch("e-file");
    mkdir(d, 0755);
    int pfd[2];
    pipe(pfd);
    printf("mark high bits: %s\n", err(fan_mark(fan, FAN_MARK_ADD, 1ULL << 32 | FAN_OPEN, AT_FDCWD, f)));
    printf("mark unknown flag: %s\n", err(fan_mark(fan, FAN_MARK_ADD | 0x10000, FAN_OPEN, AT_FDCWD, f)));
    printf("mark no cmd: %s\n", err(fan_mark(fan, 0, FAN_OPEN, AT_FDCWD, f)));
    printf("mark add|remove: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_REMOVE, FAN_OPEN, AT_FDCWD, f)));
    printf("mark mask 0: %s\n", err(fan_mark(fan, FAN_MARK_ADD, 0, AT_FDCWD, f)));
    printf("mark mask 0 bad fd: %s\n", err(fan_mark(-1, FAN_MARK_ADD, 0, AT_FDCWD, f)));
    printf("mark bad fd: %s\n", err(fan_mark(-1, FAN_MARK_ADD, FAN_OPEN, AT_FDCWD, f)));
    printf("mark pipe fd: %s\n", err(fan_mark(pfd[0], FAN_MARK_ADD, FAN_OPEN, AT_FDCWD, f)));
    printf("mark flush|add: %s\n", err(fan_mark(fan, FAN_MARK_FLUSH | FAN_MARK_ADD, FAN_OPEN, AT_FDCWD, f)));
    printf("mark flush|onlydir: %s\n", err(fan_mark(fan, FAN_MARK_FLUSH | FAN_MARK_ONLYDIR, 0, AT_FDCWD, f)));
    printf("mark q_overflow: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_Q_OVERFLOW, AT_FDCWD, f)));
    printf("mark ignore|ignored_mask: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORE | FAN_MARK_IGNORED_MASK, FAN_OPEN, AT_FDCWD, f)));
    printf("mark open_perm on notif: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN_PERM, AT_FDCWD, f)));
    printf("mark fs_error on inode: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_FS_ERROR, AT_FDCWD, f)));
    printf("mark evictable mount: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_EVICTABLE | FAN_MARK_MOUNT, FAN_OPEN, AT_FDCWD, f)));
    printf("mark create without fid: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_CREATE, AT_FDCWD, d)));
    printf("mark attrib without fid: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_ATTRIB, AT_FDCWD, f)));
    printf("mark mnt event: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_MNT_ATTACH, AT_FDCWD, f)));
    printf("mark mntns type: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_MNTNS, FAN_OPEN, AT_FDCWD, f)));
    printf("mark rename without name: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_RENAME, AT_FDCWD, d)));
    printf("mark pre_access on notif: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_PRE_ACCESS, AT_FDCWD, f)));
    printf("mark onlydir file: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_ONLYDIR, FAN_OPEN, AT_FDCWD, f)));
    printf("mark missing path: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN, AT_FDCWD, "/nonexistent/x")));
    printf("mark remove none: %s\n", err(fan_mark(fan, FAN_MARK_REMOVE, FAN_OPEN, AT_FDCWD, f)));
    printf("mark ignore dir no surv: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORE, FAN_OPEN, AT_FDCWD, d)));
    printf("mark ignore mount no surv: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORE | FAN_MARK_MOUNT, FAN_OPEN, AT_FDCWD, d)));
    printf("mark ignore file strict onlydir bits: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORE, FAN_OPEN | FAN_ONDIR, AT_FDCWD, f)));
    printf("mark on_child on file (legacy ok): %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN | FAN_EVENT_ON_CHILD | FAN_ONDIR, AT_FDCWD, f)));
    fdinfo(fan, "fdinfo on_child file");
    printf("mark null path (dirfd): %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_CLOSE_WRITE, pfd[0], NULL)));
    int dfd = open(d, O_RDONLY | O_DIRECTORY);
    printf("mark null path dir: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_ONLYDIR, FAN_OPEN | FAN_ONDIR, dfd, NULL)));
    printf("mark relative to dirfd: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_ACCESS, dfd, "..")));
    fdinfo(fan, "fdinfo three");
    // IGNORE (新しい) のあとに IGNORED_MASK (古い) は EEXIST、逆はよい
    printf("mark ignore surv on file: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORE_SURV, FAN_ACCESS, AT_FDCWD, f)));
    printf("mark ignored_mask after ignore: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORED_MASK, FAN_ACCESS, AT_FDCWD, f)));
    printf("mark ignore without surv after surv: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORE, FAN_ACCESS, AT_FDCWD, f)));
    printf("mark evictable on existing: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_EVICTABLE, FAN_ACCESS, AT_FDCWD, f)));
    fdinfo(fan, "fdinfo ignore");
    // 外す: のこりが ONDIR だけでも印はのこる。印のぜんぶを外すと消える
    printf("remove open on dir: %s\n", err(fan_mark(fan, FAN_MARK_REMOVE, FAN_OPEN, AT_FDCWD, d)));
    fdinfo(fan, "fdinfo after remove open");
    printf("remove ondir on dir: %s\n", err(fan_mark(fan, FAN_MARK_REMOVE, FAN_ONDIR, AT_FDCWD, d)));
    fdinfo(fan, "fdinfo after remove ondir");
    printf("remove ignore on file: %s\n", err(fan_mark(fan, FAN_MARK_REMOVE | FAN_MARK_IGNORE, FAN_ACCESS, AT_FDCWD, f)));
    fdinfo(fan, "fdinfo after remove ignore");
    printf("flush inode: %s\n", err(fan_mark(fan, FAN_MARK_FLUSH, 0, AT_FDCWD, NULL)));
    fdinfo(fan, "fdinfo after flush");
    // マウントとファイルシステムの印
    printf("mark mount: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_MOUNT, FAN_OPEN, AT_FDCWD, d)));
    printf("mark filesystem: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_FILESYSTEM, FAN_CLOSE_WRITE | FAN_EVENT_ON_CHILD, AT_FDCWD, d)));
    printf("mark inode too: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN, AT_FDCWD, d)));
    fdinfo(fan, "fdinfo mount sb inode");
    printf("flush mount: %s\n", err(fan_mark(fan, FAN_MARK_FLUSH | FAN_MARK_MOUNT, 0, AT_FDCWD, NULL)));
    fdinfo(fan, "fdinfo after flush mount");
    printf("flush filesystem: %s\n", err(fan_mark(fan, FAN_MARK_FLUSH | FAN_MARK_FILESYSTEM, 0, AT_FDCWD, NULL)));
    fdinfo(fan, "fdinfo after flush filesystem");
    // write (許しの答え): 小さいと EINVAL、知らない fd は ENOENT、おかしな答えは EINVAL
    struct fanotify_response r = {.fd = 5, .response = FAN_ALLOW};
    printf("write 4 bytes: %s\n", err(write(fan, &r, 4)));
    printf("write unknown fd: %s\n", err(write(fan, &r, sizeof r)));
    r.response = 7;
    printf("write bad response: %s\n", err(write(fan, &r, sizeof r)));
    r.response = FAN_DENY;
    r.fd = -1;
    printf("write fd -1: %s\n", err(write(fan, &r, sizeof r)));
    char b[64];
    printf("read empty nonblock: %s\n", err(read(fan, b, sizeof b)));
    printf("read 0 bytes: %s\n", err(read(fan, b, 0)));
    int n = -1;
    printf("FIONREAD empty: %s %d\n", err(ioctl(fan, FIONREAD, &n)), n);
    struct pollfd pf = {fan, POLLIN | POLLOUT, 0};
    printf("poll empty: %d revents 0x%x\n", poll(&pf, 1, 0), pf.revents);
    close(dfd);
    close(pfd[0]);
    close(pfd[1]);
    close(fan);
    // FAN_REPORT_PIDFD: できごとのあとに pidfd の情報 (8 バイト)。自分のものは pidfd、片づけられた子は FAN_NOPIDFD
    for (int tid = 0; tid < 2; tid++) {
        int fp = fan_init(FAN_CLASS_NOTIF | FAN_NONBLOCK | FAN_REPORT_PIDFD | (tid ? FAN_REPORT_TID : 0), O_RDONLY);
        printf("pidfd%s init: %s\n", tid ? "|tid" : "", fp >= 0 ? "ok" : err(fp));
        if (fp < 0)
            continue;
        fan_mark(fp, FAN_MARK_ADD, FAN_OPEN, AT_FDCWD, f);
        open_close("e-file", O_RDONLY);
        child_open("e-file", O_RDONLY);
        int n = -1;
        ioctl(fp, FIONREAD, &n);
        char buf[256];
        printf("pidfd read 24: %s, FIONREAD %d\n", err(read(fp, buf, 24)), n);
        ssize_t k = read(fp, buf, sizeof buf);
        char out[600] = "";
        struct fanotify_event_metadata *m = (void *)buf;
        for (; FAN_EVENT_OK(m, k); m = FAN_EVENT_NEXT(m, k)) {
            unsigned char *info = (unsigned char *)m + m->metadata_len;
            int pidfd = *(int *)(info + 4);
            char pf[64] = "";
            if (pidfd >= 0) {
                char p[64], line[128];
                snprintf(p, sizeof p, "/proc/self/fdinfo/%d", pidfd);
                FILE *fi = fopen(p, "r");
                int pid = -9;
                while (fi && fgets(line, sizeof line, fi))
                    sscanf(line, "Pid: %d", &pid);
                if (fi)
                    fclose(fi);
                snprintf(pf, sizeof pf, "pidfd->%s cloexec %d", pid == getpid() ? "self" : "?", fcntl(pidfd, F_GETFD));
                close(pidfd);
            } else
                snprintf(pf, sizeof pf, "pidfd %d", pidfd);
            if (m->fd >= 0)
                close(m->fd);
            snprintf(out + strlen(out), sizeof out - strlen(out), "[len=%u %s info type %d len %d %s]", m->event_len,
                     m->pid == getpid() ? "self" : m->pid == child_pid ? "child" : "?", info[0], *(unsigned short *)(info + 2), pf);
        }
        printf("pidfd%s events: %s\n", tid ? "|tid" : "", out);
        close(fp);
    }
    // root でないと EPERM。FID でなら (Linux 5.13 から) 作れる
    pid_t c = fork();
    if (c == 0) {
        setgid(65534);
        setuid(65534);
        printf("nonroot init notif: %s\n", err(fan_init(0, O_RDONLY)));
        printf("nonroot init unlimited_queue|fid: %s\n", err(fan_init(FAN_UNLIMITED_QUEUE | FAN_REPORT_FID, O_RDONLY)));
        int u = fan_init(FAN_REPORT_FID, O_RDONLY);
        printf("nonroot init fid: %s\n", u >= 0 ? "ok" : err(u));
        if (u >= 0) {
            printf("nonroot mark mount: %s\n", err(fan_mark(u, FAN_MARK_ADD | FAN_MARK_MOUNT, FAN_OPEN, AT_FDCWD, "/tmp")));
            printf("nonroot mark root-only dir: %s\n", err(fan_mark(u, FAN_MARK_ADD, FAN_OPEN, AT_FDCWD, "/root")));
        }
        fflush(stdout);
        _exit(0);
    }
    waitpid(c, NULL, 0);
}

static void events(void) {
    char f[300], sub[300], x[300], y[300];
    touch("f");
    path(sub, "sub");
    path(x, "sub/x");
    path(y, "sub/y");
    path(f, "f");
    mkdir(sub, 0755);
    touch("sub/x");
    mkdir(y, 0755);
    child_pid = 0;
    int fan = fan_init(FAN_CLASS_NOTIF | FAN_NONBLOCK | FAN_CLOEXEC, O_RDONLY | O_LARGEFILE);
    if (fan < 0) {
        printf("FAIL fanotify_init: %s\n", err(fan));
        return;
    }
    // ファイルの印
    printf("mark file: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN | FAN_ACCESS | FAN_MODIFY | FAN_CLOSE, AT_FDCWD, f)));
    {
        int fd = open(f, O_RDWR);
        write(fd, "abc", 3);
        lseek(fd, 0, SEEK_SET);
        char b[8];
        read(fd, b, sizeof b);
        close(fd);
    }
    drain(fan, "open rdwr write read close");
    read_file("f");
    drain(fan, "read only");
    {
        int fd = open(f, O_RDONLY);
        lseek(fd, 0, SEEK_END);
        char b[8];
        read(fd, b, sizeof b);
        close(fd);
    }
    drain(fan, "read at eof");
    {
        int fd = open(f, O_WRONLY);
        write(fd, "", 0);
        close(fd);
    }
    drain(fan, "write 0 bytes");
    {
        int fd = open(f, O_WRONLY);
        char b[4] = "wxyz";
        pwrite(fd, b, 4, 2);
        close(fd);
        fd = open(f, O_RDONLY);
        pread(fd, b, 4, 1);
        close(fd);
    }
    drain(fan, "pwrite then pread");
    open_close("f", O_WRONLY | O_TRUNC);
    drain(fan, "open O_TRUNC");
    truncate(f, 3);
    {
        int fd = open(f, O_WRONLY);
        drain(fan, "truncate");
        ftruncate(fd, 2);
        drain(fan, "ftruncate (fd open)");
        close(fd);
    }
    drain(fan, "after ftruncate close");
    chmod(f, 0600);
    chmod(f, 0644);
    drain(fan, "chmod");
    open_close("f", O_PATH);
    drain(fan, "O_PATH");
    child_open("f", O_RDONLY);
    drain(fan, "child open");
    // 読まれていないものに足す: 自分が開く、子が開いて閉じる、自分が閉じる
    {
        int fd = open(f, O_RDONLY);
        child_open("f", O_RDONLY);
        close(fd);
    }
    drain(fan, "merge into older");
    {
        // 知らせの fd: 開きかた、読んでもできごとはない
        open_close("f", O_RDONLY);
        char buf[256];
        ssize_t n = read(fan, buf, sizeof buf);
        struct fanotify_event_metadata *m = (void *)buf;
        if (n >= (ssize_t)sizeof *m && m->fd >= 0) {
            char b[8], ps[300];
            fdpath(ps, sizeof ps, m->fd);
            int fl = fcntl(m->fd, F_GETFL), fdf = fcntl(m->fd, F_GETFD);
            ssize_t r = read(m->fd, b, 2);
            off_t pos = lseek(m->fd, 0, SEEK_CUR);
            close(m->fd);
            printf("event fd: %s F_GETFL 0x%x F_GETFD %d read %zd pos %lld\n", ps, fl, fdf, r, (long long)pos);
        } else
            printf("event fd: n %zd %s\n", n, err(n));
        drain(fan, "after using event fd");
    }
    // FIONREAD・poll・小さい read
    {
        open_close("f", O_RDONLY);
        child_open("f", O_RDONLY);
        int n = -1;
        ioctl(fan, FIONREAD, &n);
        struct pollfd pf = {fan, POLLIN, 0};
        int pr = poll(&pf, 1, 0);
        char buf[64];
        printf("two events: FIONREAD %d, poll %d revents 0x%x\n", n, pr, pf.revents);
        printf("read 23: %s\n", err(read(fan, buf, 23)));
        ssize_t r = read(fan, buf, 30);
        struct fanotify_event_metadata *m = (void *)buf;
        if (r > 0 && m->fd >= 0)
            close(m->fd);
        ioctl(fan, FIONREAD, &n);
        printf("read 30: %s, then FIONREAD %d\n", err(r), n);
        drain(fan, "rest");
        pf.revents = 0;
        printf("poll after: %d revents 0x%x\n", poll(&pf, 1, 0), pf.revents);
    }
    // 外す
    printf("remove file mark: %s\n", err(fan_mark(fan, FAN_MARK_REMOVE, FAN_OPEN | FAN_ACCESS | FAN_MODIFY | FAN_CLOSE, AT_FDCWD, f)));
    read_file("f");
    drain(fan, "after remove");
    // ディレクトリの印
    printf("mark dir: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN | FAN_CLOSE_NOWRITE | FAN_ACCESS, AT_FDCWD, sub)));
    read_file("sub/x");
    open_close("sub", O_RDONLY | O_DIRECTORY);
    drain(fan, "dir mark: child and dir");
    printf("mark dir ondir: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_ONDIR, AT_FDCWD, sub)));
    open_close("sub", O_RDONLY | O_DIRECTORY);
    {
        DIR *dd = opendir(sub);
        while (dd && readdir(dd))
            ;
        if (dd)
            closedir(dd);
    }
    drain(fan, "dir mark ondir: open, readdir");
    printf("mark dir on_child: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_EVENT_ON_CHILD, AT_FDCWD, sub)));
    read_file("sub/x");
    open_close("sub/y", O_RDONLY | O_DIRECTORY);
    open_close("sub/y/.", O_RDONLY | O_DIRECTORY);
    drain(fan, "dir mark on_child: child file, child dir");
    {
        char z[300];
        path(z, "sub/y/z");
        int fd = open(z, O_WRONLY | O_CREAT, 0644);
        close(fd);
    }
    drain(fan, "grandchild");
    // 無視: 子 x に IGNORED_MASK (OPEN)
    printf("ignored_mask on x: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORED_MASK, FAN_OPEN, AT_FDCWD, x)));
    read_file("sub/x");
    drain(fan, "x ignored open");
    {
        int fd = open(x, O_WRONLY);
        write(fd, "m", 1);
        close(fd);
    }
    drain(fan, "x written");
    read_file("sub/x");
    drain(fan, "x after write (ignore cleared)");
    printf("ignored_mask surv on x: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORED_MASK | FAN_MARK_IGNORED_SURV_MODIFY, FAN_OPEN, AT_FDCWD, x)));
    {
        int fd = open(x, O_WRONLY);
        write(fd, "m", 1);
        close(fd);
    }
    read_file("sub/x");
    drain(fan, "x surv after write");
    {
        // 書く口で開いているあいだは SURV_MODIFY のない無視は置かれない (0 を返す)
        int fd = open(f, O_WRONLY);
        printf("ignored_mask on f open for write: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORED_MASK, FAN_OPEN, AT_FDCWD, f)));
        close(fd);
    }
    fdinfo(fan, "fdinfo dir and x");
    // ディレクトリそのものの古い無視: 子を見ている (ON_CHILD) ので子のできごとも
    printf("ignored_mask on sub: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORED_MASK, FAN_ACCESS, AT_FDCWD, sub)));
    read_file("sub/x");
    drain(fan, "sub legacy ignore access");
    printf("flush: %s\n", err(fan_mark(fan, FAN_MARK_FLUSH, 0, AT_FDCWD, NULL)));
    // 新しい無視 (FAN_MARK_IGNORE): 印の ON_CHILD がなければ子には効かない
    printf("mark sub on_child: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN | FAN_CLOSE_NOWRITE | FAN_EVENT_ON_CHILD | FAN_ONDIR, AT_FDCWD, sub)));
    printf("ignore surv on sub (no flags): %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORE_SURV, FAN_OPEN, AT_FDCWD, sub)));
    read_file("sub/x");
    open_close("sub", O_RDONLY | O_DIRECTORY);
    drain(fan, "new ignore without flags: child, dir");
    printf("ignore surv on sub (ondir|on_child): %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORE_SURV, FAN_OPEN | FAN_ONDIR | FAN_EVENT_ON_CHILD, AT_FDCWD, sub)));
    read_file("sub/x");
    open_close("sub", O_RDONLY | O_DIRECTORY);
    drain(fan, "new ignore with flags: child, dir");
    fdinfo(fan, "fdinfo new ignore");
    printf("flush: %s\n", err(fan_mark(fan, FAN_MARK_FLUSH, 0, AT_FDCWD, NULL)));
    // マウントの印 (ディレクトリの外のものは数えない)
    printf("mark mount: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_MOUNT, FAN_OPEN | FAN_CLOSE_WRITE, AT_FDCWD, dir)));
    read_file("f");
    touch("sub/x");
    open_close("sub", O_RDONLY | O_DIRECTORY);
    drain_f(fan, "mount mark", 1);
    printf("ignored_mask on f: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_IGNORED_MASK, FAN_OPEN, AT_FDCWD, f)));
    read_file("f");
    touch("f");
    drain_f(fan, "mount mark, f ignored open", 1);
    printf("flush mount: %s\n", err(fan_mark(fan, FAN_MARK_FLUSH | FAN_MARK_MOUNT, 0, AT_FDCWD, NULL)));
    printf("flush: %s\n", err(fan_mark(fan, FAN_MARK_FLUSH, 0, AT_FDCWD, NULL)));
    // ファイルシステムの印
    printf("mark filesystem: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_FILESYSTEM, FAN_OPEN | FAN_ONDIR, AT_FDCWD, dir)));
    read_file("sub/x");
    open_close("sub", O_RDONLY | O_DIRECTORY);
    drain_f(fan, "filesystem mark", 1);
    // 同じグループの、ファイルシステムの印とファイルの印は 1 つのできごとに
    printf("mark file access: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_ACCESS, AT_FDCWD, x)));
    read_file("sub/x");
    drain_f(fan, "filesystem and inode", 1);
    printf("flush filesystem: %s\n", err(fan_mark(fan, FAN_MARK_FLUSH | FAN_MARK_FILESYSTEM, 0, AT_FDCWD, NULL)));
    printf("flush: %s\n", err(fan_mark(fan, FAN_MARK_FLUSH, 0, AT_FDCWD, NULL)));
    close(fan);
    // 開く口 O_RDWR と O_APPEND (書く口で開いた fd を閉じると CLOSE_WRITE だが、知らせの fd はできごとを出さない)
    fan = fan_init(FAN_CLASS_NOTIF | FAN_NONBLOCK, O_RDWR | O_APPEND);
    fan_mark(fan, FAN_MARK_ADD, FAN_OPEN | FAN_CLOSE | FAN_MODIFY, AT_FDCWD, f);
    read_file("f");
    {
        char buf[256];
        ssize_t n = read(fan, buf, sizeof buf);
        struct fanotify_event_metadata *m = (void *)buf;
        if (n >= (ssize_t)sizeof *m && m->fd >= 0) {
            int fl = fcntl(m->fd, F_GETFL), fdf = fcntl(m->fd, F_GETFD);
            ssize_t w = write(m->fd, "Z", 1);
            close(m->fd);
            printf("rdwr event fd: F_GETFL 0x%x F_GETFD %d write %zd\n", fl, fdf, w);
        } else
            printf("rdwr event fd: n %zd %s\n", n, err(n));
        drain(fan, "after writing event fd");
    }
    close(fan);
    // 待つ read (O_NONBLOCK なし): 子が 0.1 秒あとに開く
    fan = fan_init(FAN_CLASS_NOTIF, O_RDONLY);
    fan_mark(fan, FAN_MARK_ADD, FAN_OPEN, AT_FDCWD, f);
    {
        pid_t p = fork();
        if (p == 0) {
            usleep(100000);
            open_close("f", O_RDONLY);
            _exit(0);
        }
        child_pid = p;
        char buf[256];
        ssize_t n = read(fan, buf, sizeof buf);
        struct fanotify_event_metadata *m = (void *)buf;
        char ms[100] = "";
        if (n > 0) {
            maskstr(ms, sizeof ms, m->mask);
            if (m->fd >= 0)
                close(m->fd);
        }
        printf("blocking read: %s %s %s\n", err(n), ms, n > 0 && m->pid == p ? "child" : "?");
        waitpid(p, NULL, 0);
    }
    close(fan);
    // あふれ: max_queued_events を 4 にしてから作ったもの
    {
        int sf = open("/proc/sys/fs/fanotify/max_queued_events", O_RDWR);
        char old[32] = "";
        ssize_t k = sf >= 0 ? read(sf, old, sizeof old - 1) : -1;
        old[k > 0 ? k : 0] = 0;
        printf("max_queued_events: %s", old[0] ? old : "?\n");
        if (sf >= 0) {
            lseek(sf, 0, SEEK_SET);
            write(sf, "4\n", 2);
        }
        fan = fan_init(FAN_CLASS_NOTIF | FAN_NONBLOCK, O_RDONLY);
        if (sf >= 0) {
            lseek(sf, 0, SEEK_SET);
            write(sf, old, strlen(old));
            close(sf);
        }
        fan_mark(fan, FAN_MARK_ADD, FAN_OPEN | FAN_EVENT_ON_CHILD, AT_FDCWD, sub);
        for (int i = 0; i < 7; i++) {
            char nm[32];
            snprintf(nm, sizeof nm, "sub/o%d", i);
            touch(nm);
        }
        int n = -1;
        ioctl(fan, FIONREAD, &n);
        printf("overflow FIONREAD: %d\n", n);
        drain(fan, "overflow");
        touch("sub/o0");
        drain(fan, "after overflow");
        close(fan);
        for (int i = 0; i < 7; i++) {
            char nm[300];
            snprintf(nm, sizeof nm, "%s/sub/o%d", dir, i);
            unlink(nm);
        }
    }
    FILE *g = fopen("/proc/sys/fs/fanotify/max_user_groups", "r");
    int mg = -1;
    if (g) {
        fscanf(g, "%d", &mg);
        fclose(g);
    }
    printf("max_user_groups: %d, max_user_marks %s\n", mg, access("/proc/sys/fs/fanotify/max_user_marks", R_OK) == 0 ? "readable" : "missing");
    char z[300];
    path(z, "sub/y/z");
    unlink(z);
    rmdir(y);
    unlink(x);
    rmdir(sub);
    unlink(f);
}


// ---- 許しを待つできごと ----

#define DENY_ERRNO(e) (FAN_DENY | ((unsigned)(e) << 24))

// 許しのできごとを 1 つ読んで 1 行に (3 秒待つ)。その fd を返す (なければ -1。読めなければ -2)
static int perm_read(int fan, const char *label, pid_t who) {
    struct pollfd pf = {fan, POLLIN, 0};
    if (poll(&pf, 1, 3000) != 1) {
        printf("%s: no event\n", label);
        return -2;
    }
    char buf[256];
    ssize_t n = read(fan, buf, sizeof buf);
    struct fanotify_event_metadata *m = (void *)buf;
    if (n < (ssize_t)sizeof *m) {
        printf("%s: read %s\n", label, err(n));
        return -2;
    }
    char ms[100], p[300];
    maskstr(ms, sizeof ms, m->mask);
    if (m->fd >= 0)
        fdpath(p, sizeof p, m->fd);
    else
        snprintf(p, sizeof p, "%d", m->fd);
    printf("%s: %zd bytes %s %s fd %s\n", label, n, ms, m->pid == who ? "child" : m->pid == getpid() ? "self" : "other", p);
    return m->fd;
}

static void respond(int fan, int fd, unsigned resp, const char *label) {
    struct fanotify_response r = {.fd = fd, .response = resp};
    printf("%s: %s\n", label, err(write(fan, &r, sizeof r)));
}

// 答えて fd を閉じる
static void answer(int fan, int fd, unsigned resp, const char *label) {
    if (fd == -2)
        return;
    respond(fan, fd, resp, label);
    if (fd >= 0)
        close(fd);
}

static void child_done(pid_t c, const char *label) {
    int st = 0;
    waitpid(c, &st, 0);
    if (WIFSIGNALED(st))
        printf("%s: killed %d\n", label, WTERMSIG(st));
    else if (WEXITSTATUS(st) == 0)
        printf("%s: ok\n", label);
    else {
        errno = WEXITSTATUS(st);
        printf("%s: %s\n", label, err(-1));
    }
}

static volatile int got_usr1;
static void on_usr1(int s) {
    (void)s;
    got_usr1 = 1;
}

// 子が name を開き (how: 0 開くだけ、1 1 バイト読む、2 O_TRUNC で書く口、3 getdents、4 シグナルの受け手を置いて開く)、閉じる。
// 終わりの番号は 0 か errno (4 は受け手が動いていれば 64 を足す)。fan は子では閉じる (グループを持たないように)
static pid_t child_access(int fan, const char *name, int how) {
    pid_t c = fork();
    if (c == 0) {
        close(fan);
        if (how == 4) {
            struct sigaction sa = {0};
            sa.sa_handler = on_usr1;
            sigaction(SIGUSR1, &sa, NULL);
        }
        char p[300];
        path(p, name);
        int fd = open(p, how == 2 ? O_WRONLY | O_TRUNC : how == 3 ? O_RDONLY | O_DIRECTORY : O_RDONLY);
        if (how == 4)
            _exit((fd < 0 ? errno : 0) | (got_usr1 ? 64 : 0));
        if (fd < 0)
            _exit(errno);
        char b[256];
        if (how == 1 && read(fd, b, 1) < 0)
            _exit(errno);
        if (how == 3 && syscall(SYS_getdents64, fd, b, sizeof b) < 0)
            _exit(errno);
        close(fd);
        _exit(0);
    }
    return c;
}

static int wait_event(int fan, int ms) {
    struct pollfd pf = {fan, POLLIN, 0};
    return poll(&pf, 1, ms);
}

// 来るものにみな FAN_ALLOW で答える (ms のあいだ来なくなるまで)。来なければ none
static void allow_all(int fan, const char *label, pid_t who, int ms) {
    int k = 0;
    while (wait_event(fan, ms) == 1) {
        int fd = perm_read(fan, label, who);
        if (fd == -2)
            break;
        answer(fan, fd, FAN_ALLOW, "  allow");
        k++;
    }
    if (!k)
        printf("%s: none\n", label);
}

static void file_size(const char *name, const char *label) {
    char p[300];
    path(p, name);
    struct stat st;
    printf("%s: %s size %lld\n", label, err(stat(p, &st)), (long long)st.st_size);
}

// inotify のできごとを読んで 1 行に (できごとと名前。in は O_NONBLOCK)
static void in_drain(int in, const char *label) {
    static const struct { uint32_t b; const char *s; } nm[] = {
        {IN_OPEN, "OPEN"}, {IN_ACCESS, "ACCESS"}, {IN_CLOSE_NOWRITE, "CLOSE_NOWRITE"}, {IN_CLOSE_WRITE, "CLOSE_WRITE"},
        {IN_MODIFY, "MODIFY"}, {IN_ATTRIB, "ATTRIB"}, {IN_CREATE, "CREATE"}, {IN_DELETE, "DELETE"},
    };
    char buf[4096], out[2000];
    out[0] = 0;
    ssize_t n;
    while ((n = read(in, buf, sizeof buf)) > 0)
        for (char *p = buf; p < buf + n;) {
            struct inotify_event *e = (void *)p;
            char ms[100] = "";
            uint32_t m = e->mask;
            for (size_t i = 0; i < sizeof nm / sizeof nm[0]; i++)
                if (m & nm[i].b) {
                    snprintf(ms + strlen(ms), sizeof ms - strlen(ms), "%s%s", ms[0] ? "|" : "", nm[i].s);
                    m &= ~nm[i].b;
                }
            if (m)
                snprintf(ms + strlen(ms), sizeof ms - strlen(ms), "%s0x%x", ms[0] ? "|" : "", m);
            // O_TMPFILE のもの (#番号) の番号は出さない
            const char *nmv = !e->len ? "-" : e->name[0] == '#' ? "#N" : e->name;
            snprintf(out + strlen(out), sizeof out - strlen(out), "%s%s %s", out[0] ? ", " : "", ms, nmv);
            p += sizeof *e + e->len;
        }
    printf("%s: %s\n", label, out[0] ? out : "none");
}

// 子に exec させて終わるのを待つ (argv は NULL で終わる)
static void exec_child(int fan, char *const *argv, const char *label) {
    pid_t c = fork();
    if (c == 0) {
        if (fan >= 0)
            close(fan);
        execv(argv[0], argv);
        _exit(errno);
    }
    child_done(c, label);
}

// exec で開いたもの (Linux の do_open_execat の fsnotify_open: OPEN | OPEN_EXEC)、exec の中の読み (prepare_binprm と
// load_elf_binary の kernel_read: ACCESS_PERM と ACCESS)、閉じる (fput は task_work: execve から戻るとき。プログラムは
// 写した vma と mm->exe_file が持つので、プロセスが終わるか次の exec で: CLOSE_NOWRITE)。prog はこのプログラムを写したもの
static void exec_events(const char *prog) {
    char sc[300], bad[300], f[300];
    path(sc, "p-script");
    path(bad, "p-bad");
    path(f, "p-file");
    // fd で知らせるグループ: 動いているあいだ (OPEN | OPEN_EXEC と ACCESS をまとめたもの) と、終わったあと
    int fan = fan_init(FAN_CLASS_NOTIF | FAN_NONBLOCK, O_RDONLY);
    printf("mark exec events: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN | FAN_OPEN_EXEC | FAN_ACCESS | FAN_CLOSE_NOWRITE, AT_FDCWD, prog)));
    int go[2], ready[2];
    if (pipe(go) || pipe(ready))
        return;
    pid_t c = fork();
    if (c == 0) {
        close(fan);
        dup2(go[0], 0);
        dup2(ready[1], 1);
        close(go[0]);
        close(go[1]);
        close(ready[0]);
        close(ready[1]);
        execl(prog, prog, "--wait", (char *)NULL);
        _exit(errno);
    }
    child_pid = c;
    close(go[0]);
    close(ready[1]);
    char r;
    printf("exec: running %s\n", read(ready[0], &r, 1) == 1 ? "yes" : "no");
    drain(fan, "exec: while running");
    write(go[1], "g", 1);
    close(go[1]);
    close(ready[0]);
    child_done(c, "exec: child");
    drain(fan, "exec: after exit");
    close(fan);
    // OPEN_EXEC だけの印: ふつうに開いても知らせず、exec で開くと OPEN_EXEC だけ
    fan = fan_init(FAN_CLASS_NOTIF | FAN_NONBLOCK, O_RDONLY);
    printf("mark open_exec: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN_EXEC, AT_FDCWD, prog)));
    int fd = open(prog, O_RDONLY);
    close(fd);
    char *noop[] = {(char *)prog, "--noop", NULL};
    exec_child(fan, noop, "exec: open_exec child");
    child_pid = 0;
    drain(fan, "exec: open_exec");
    close(fan);
    // 読む許し: exec の中の読み 1 つごとに 1 つ (まとめない)
    fan = fan_init(FAN_CLASS_CONTENT | FAN_NONBLOCK, O_RDONLY);
    printf("mark exec access_perm: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_ACCESS_PERM, AT_FDCWD, prog)));
    c = fork();
    if (c == 0) {
        close(fan);
        execl(prog, prog, "--noop", (char *)NULL);
        _exit(errno);
    }
    allow_all(fan, "exec: access perm", c, 300);
    child_done(c, "exec: access perm child");
    close(fan);
    // inotify でならびを見る: #! のスクリプト (インタプリタはこのプログラム)、ELF でないもの、AT_EXECVE_CHECK、
    // 動いているプログラムからの exec (前のプログラムと O_CLOEXEC の口を閉じる順)
    fd = open(sc, O_WRONLY | O_CREAT | O_TRUNC, 0755);
    dprintf(fd, "#!%s --noop\n", prog);
    close(fd);
    fd = open(bad, O_WRONLY | O_CREAT | O_TRUNC, 0755);
    write(fd, "garbage\n", 8);
    close(fd);
    int in = inotify_init1(IN_NONBLOCK);
    printf("inotify watch: %s\n", err(inotify_add_watch(in, dir, IN_OPEN | IN_ACCESS | IN_CLOSE_NOWRITE) > 0 ? 0 : -1));
    char *script[] = {sc, NULL};
    exec_child(-1, script, "exec: script child");
    in_drain(in, "exec: script");
    char *badv[] = {bad, NULL};
    exec_child(-1, badv, "exec: bad child");
    in_drain(in, "exec: bad");
    char *argv[] = {(char *)prog, NULL}, *envp[] = {NULL};
    printf("execve check: %s\n", err(syscall(SYS_execveat, AT_FDCWD, prog, argv, envp, AT_EXECVE_CHECK)));
    in_drain(in, "exec: check");
    char *again[] = {(char *)prog, "--exec", sc, f, NULL};
    exec_child(-1, again, "exec: again child");
    in_drain(in, "exec: again");
    close(in);
    unlink(sc);
    unlink(bad);
}

// O_TMPFILE で開いたもの (Linux の vfs_tmpfile: finish_open の do_dentry_open で OPEN_PERM、それから fsnotify_open で
// OPEN。名前は "#番号" で、入っているディレクトリの子として知らせる。fd のパスは "/dir/#番号 (deleted)"。linkat で名前を
// つけても、開いた口は名前のないまま)
static void tmpfile_events(void) {
    char t[300];
    path(t, "p-tmp");
    // 許し: ディレクトリの ON_CHILD の印。許せば開け、だめなら EPERM
    int fan = fan_init(FAN_CLASS_CONTENT | FAN_NONBLOCK, O_RDONLY);
    printf("mark tmpfile open_perm: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN_PERM | FAN_EVENT_ON_CHILD, AT_FDCWD, dir)));
    for (int deny = 0; deny < 2; deny++) {
        pid_t c = fork();
        if (c == 0) {
            close(fan);
            int fd = open(dir, O_TMPFILE | O_RDWR, 0600);
            _exit(fd < 0 ? errno : 0);
        }
        answer(fan, perm_read(fan, "tmpfile: perm event", c), deny ? FAN_DENY : FAN_ALLOW, deny ? "answer deny" : "answer allow");
        child_done(c, deny ? "tmpfile denied" : "tmpfile allowed");
    }
    close(fan);
    // fd で知らせるものと inotify: 開く、書く、名前をつける、閉じる
    fan = fan_init(FAN_CLASS_NOTIF | FAN_NONBLOCK, O_RDONLY);
    printf("mark tmpfile events: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN | FAN_CLOSE | FAN_MODIFY | FAN_EVENT_ON_CHILD, AT_FDCWD, dir)));
    int in = inotify_init1(IN_NONBLOCK);
    printf("tmpfile inotify watch: %s\n", err(inotify_add_watch(in, dir, IN_OPEN | IN_CLOSE | IN_MODIFY | IN_CREATE | IN_ATTRIB) > 0 ? 0 : -1));
    int fd = open(dir, O_TMPFILE | O_RDWR, 0600);
    printf("tmpfile: %s\n", fd >= 0 ? "ok" : err(fd));
    write(fd, "x", 1);
    drain(fan, "tmpfile: written");
    char l[64];
    snprintf(l, sizeof l, "/proc/self/fd/%d", fd);
    printf("tmpfile link: %s\n", err(linkat(AT_FDCWD, l, AT_FDCWD, t, AT_SYMLINK_FOLLOW)));
    char ps[300];
    fdpath(ps, sizeof ps, fd);
    printf("tmpfile path after link: %s\n", ps);
    close(fd);
    drain(fan, "tmpfile: closed");
    in_drain(in, "tmpfile: inotify");
    close(in);
    close(fan);
    unlink(t);
}

// ---- mmap で写したもの ----
// 閉じる (CLOSE_WRITE / CLOSE_NOWRITE) のは開いたもの (struct file) の最後の参照を落としたとき (Linux の __fput)。写した
// vma も持つ (vm_file) ので、fd を閉じても写しがあれば知らせず、最後の写しを外したとき (munmap、上に写す、終わる) に。
// fork した子の写しも、分けた領域 (mprotect、一部の munmap) も持つ。inotify も同じ。flock も最後の参照で外れる
static void mmap_events(void) {
    char f[300];
    touch("m");
    path(f, "m");
    child_pid = 0;
    long pg = sysconf(_SC_PAGESIZE);
    int fan = fan_init(FAN_CLASS_NOTIF | FAN_NONBLOCK | FAN_CLOEXEC, O_RDONLY | O_LARGEFILE);
    if (fan < 0) {
        printf("FAIL fanotify_init: %s\n", err(fan));
        return;
    }
    printf("mark mmap file: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN | FAN_ACCESS | FAN_MODIFY | FAN_CLOSE, AT_FDCWD, f)));
    // MAP_PRIVATE で読む: fd を閉じても CLOSE はなく、munmap で
    {
        int fd = open(f, O_RDONLY);
        char *p = mmap(NULL, pg, PROT_READ, MAP_PRIVATE, fd, 0);
        close(fd);
        drain(fan, "mmap: private, close fd");
        printf("mmap: read %c\n", p != MAP_FAILED ? p[0] : '?');
        drain(fan, "mmap: touch the mapping");
        munmap(p, pg);
        drain(fan, "mmap: munmap");
    }
    // MAP_SHARED で書く (O_RDWR): munmap で CLOSE_WRITE (写しに書いても MODIFY はない)
    {
        int fd = open(f, O_RDWR);
        char *p = mmap(NULL, pg, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        close(fd);
        if (p != MAP_FAILED)
            p[0] = 'H';
        drain(fan, "mmap: shared write, close fd");
        munmap(p, pg);
        drain(fan, "mmap: munmap shared");
    }
    // 2 つ写して fd を閉じ、1 つずつ外す
    {
        int fd = open(f, O_RDONLY);
        char *a = mmap(NULL, pg, PROT_READ, MAP_PRIVATE, fd, 0);
        char *b = mmap(NULL, pg, PROT_READ, MAP_SHARED, fd, 0);
        close(fd);
        drain(fan, "mmap: two mappings, close fd");
        munmap(a, pg);
        drain(fan, "mmap: unmap first");
        munmap(b, pg);
        drain(fan, "mmap: unmap second");
    }
    // 分けた領域: 2 ページ写して mprotect で分け、1 ページずつ外す
    {
        int fd = open(f, O_RDONLY);
        char *p = mmap(NULL, 2 * pg, PROT_READ, MAP_PRIVATE, fd, 0);
        close(fd);
        mprotect(p, pg, PROT_NONE);
        drain(fan, "mmap: split, close fd");
        munmap(p + pg, pg);
        drain(fan, "mmap: unmap second page");
        munmap(p, pg);
        drain(fan, "mmap: unmap first page");
    }
    // 上に写す (MAP_FIXED の無名) と、外したことになる
    {
        int fd = open(f, O_RDONLY);
        char *p = mmap(NULL, pg, PROT_READ, MAP_PRIVATE, fd, 0);
        close(fd);
        drain(fan, "mmap: before map fixed");
        void *q = mmap(p, pg, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
        drain(fan, "mmap: map fixed over");
        munmap(q, pg);
    }
    // fork した子も写しを持つ: 親が外しても、子が終わるまで
    {
        int fd = open(f, O_RDONLY);
        char *p = mmap(NULL, pg, PROT_READ, MAP_PRIVATE, fd, 0);
        close(fd);
        int pp[2];
        pipe(pp);
        pid_t c = fork();
        if (c == 0) {
            char ch;
            close(pp[1]);
            read(pp[0], &ch, 1);
            _exit(0);
        }
        child_pid = c;
        close(pp[0]);
        munmap(p, pg);
        drain(fan, "mmap: fork, parent unmap");
        close(pp[1]);
        waitpid(c, NULL, 0);
        drain(fan, "mmap: child exit");
    }
    // 子が写して fd を閉じ、写したまま終わる
    {
        pid_t c = fork();
        if (c == 0) {
            int fd = open(f, O_RDONLY);
            mmap(NULL, pg, PROT_READ, MAP_PRIVATE, fd, 0);
            close(fd);
            _exit(0);
        }
        child_pid = c;
        waitpid(c, NULL, 0);
        drain(fan, "mmap: child maps and exits");
    }
    close(fan);
    // inotify も同じ (IN_CLOSE_NOWRITE は munmap で)
    {
        int in = inotify_init1(IN_NONBLOCK | IN_CLOEXEC);
        printf("mmap: inotify watch: %s\n", err(inotify_add_watch(in, f, IN_OPEN | IN_CLOSE) > 0 ? 0 : -1));
        int fd = open(f, O_RDONLY);
        char *p = mmap(NULL, pg, PROT_READ, MAP_PRIVATE, fd, 0);
        close(fd);
        in_drain(in, "mmap: inotify close fd");
        munmap(p, pg);
        in_drain(in, "mmap: inotify munmap");
        close(in);
    }
    // flock も写しが持つ (見張りのないとき): fd を閉じても外れず、munmap で外れる
    {
        int fd = open(f, O_RDONLY);
        printf("mmap: flock %s\n", err(flock(fd, LOCK_EX)));
        char *p = mmap(NULL, pg, PROT_READ, MAP_PRIVATE, fd, 0);
        close(fd);
        int fd2 = open(f, O_RDONLY);
        printf("mmap: flock other while mapped %s\n", err(flock(fd2, LOCK_EX | LOCK_NB)));
        munmap(p, pg);
        printf("mmap: flock other after munmap %s\n", err(flock(fd2, LOCK_EX | LOCK_NB)));
        close(fd2);
    }
    unlink(f);
}

static void perms(const char *self) {
    char f[300], d[300], prog[300];
    path(f, "p-file");
    path(d, "p-dir");
    path(prog, "p-prog");
    touch("p-file");
    mkdir(d, 0755);
    printf("init content|pre_content: %s\n", err(fan_init(FAN_CLASS_CONTENT | FAN_CLASS_PRE_CONTENT, O_RDONLY)));
    int fan = fan_init(FAN_CLASS_CONTENT | FAN_NONBLOCK, O_RDONLY);
    printf("init content: %s\n", fan >= 0 ? "ok" : err(fan));
    printf("mark open_perm: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN_PERM, AT_FDCWD, f)));
    printf("mark pre_access on content: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_PRE_ACCESS, AT_FDCWD, f)));
    fdinfo(fan, "fdinfo content");
    // 許す: 子の open が戻る。同じ fd に 2 度は ENOENT
    pid_t c = child_access(fan, "p-file", 0);
    int efd = perm_read(fan, "open event", c);
    respond(fan, efd, FAN_ALLOW, "answer allow");
    respond(fan, efd, FAN_ALLOW, "answer again");
    if (efd >= 0)
        close(efd);
    child_done(c, "child open allowed");
    // 許さない: CONTENT のグループは errno をつけられない。O_TRUNC は切りつめない
    c = child_access(fan, "p-file", 2);
    efd = perm_read(fan, "open trunc event", c);
    respond(fan, efd, DENY_ERRNO(EIO), "deny with errno on content");
    respond(fan, efd, FAN_DENY | FAN_AUDIT, "deny with audit (not enabled)");
    respond(fan, efd, FAN_ALLOW | FAN_DENY, "allow|deny");
    answer(fan, efd, FAN_DENY, "answer deny");
    child_done(c, "child open trunc denied");
    file_size("p-file", "after denied trunc");
    // 読む許し (開く許しのあとに)
    printf("mark access_perm: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_ACCESS_PERM, AT_FDCWD, f)));
    c = child_access(fan, "p-file", 1);
    answer(fan, perm_read(fan, "read: open event", c), FAN_ALLOW, "answer allow");
    answer(fan, perm_read(fan, "read: access event", c), FAN_DENY, "answer deny");
    child_done(c, "child read denied");
    // ディレクトリの getdents (ONDIR がいる。知らせには出ない)
    printf("mark access_perm on dir: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_ACCESS_PERM, AT_FDCWD, d)));
    c = child_access(fan, "p-dir", 3);
    allow_all(fan, "getdents without ondir", c, 300);
    child_done(c, "child getdents");
    printf("mark access_perm|ondir on dir: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_ACCESS_PERM | FAN_ONDIR, AT_FDCWD, d)));
    c = child_access(fan, "p-dir", 3);
    answer(fan, perm_read(fan, "getdents event", c), FAN_DENY, "answer deny");
    child_done(c, "child getdents denied");
    printf("remove access_perm: %s\n", err(fan_mark(fan, FAN_MARK_REMOVE, FAN_ACCESS_PERM, AT_FDCWD, f)));
    // 待つあいだのシグナルでは戻らない (受け手は答えのあとで)
    c = child_access(fan, "p-file", 4);
    efd = perm_read(fan, "signal: open event", c);
    kill(c, SIGUSR1);
    usleep(100000);
    answer(fan, efd, FAN_ALLOW, "answer allow after signal");
    {
        int st = 0;
        waitpid(c, &st, 0);
        int code = WIFEXITED(st) ? WEXITSTATUS(st) : -1;
        errno = code & 63;
        printf("child with signal: open %s, handler %d\n", code < 0 ? "killed" : (code & 63) ? err(-1) : "ok", code >= 0 && (code & 64) ? 1 : 0);
    }
    // 読まれる前に kill: できごとはなくなる
    c = child_access(fan, "p-file", 0);
    printf("kill before read: event %d\n", wait_event(fan, 3000));
    kill(c, SIGKILL);
    child_done(c, "child killed before read");
    char b[64];
    printf("read after kill: %s\n", err(read(fan, b, sizeof b)));
    // 読まれたあとに kill: 答えはまだ受けつける
    c = child_access(fan, "p-file", 0);
    efd = perm_read(fan, "kill after read: open event", c);
    kill(c, SIGKILL);
    child_done(c, "child killed after read");
    answer(fan, efd, FAN_ALLOW, "answer after kill");
    // グループを閉じると、待っているものは許される (読まれる前のもの、読まれたもの)
    c = child_access(fan, "p-file", 0);
    printf("close before read: event %d\n", wait_event(fan, 3000));
    close(fan);
    child_done(c, "child after group closed (unread)");
    fan = fan_init(FAN_CLASS_CONTENT | FAN_NONBLOCK, O_RDONLY);
    fan_mark(fan, FAN_MARK_ADD, FAN_OPEN_PERM, AT_FDCWD, f);
    c = child_access(fan, "p-file", 0);
    efd = perm_read(fan, "close after read: open event", c);
    if (efd >= 0)
        close(efd);
    close(fan);
    child_done(c, "child after group closed (read)");
    // PRE_CONTENT のグループ: errno をつけて許さない。ALLOW に errno と、決まりにない errno は EINVAL。先に聞かれる
    int pre = fan_init(FAN_CLASS_PRE_CONTENT | FAN_NONBLOCK, O_RDONLY);
    fan = fan_init(FAN_CLASS_CONTENT | FAN_NONBLOCK, O_RDONLY);
    printf("init pre_content: %s\n", pre >= 0 ? "ok" : err(pre));
    printf("mark open_perm pre: %s\n", err(fan_mark(pre, FAN_MARK_ADD, FAN_OPEN_PERM, AT_FDCWD, f)));
    printf("mark open_perm content: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN_PERM, AT_FDCWD, f)));
    c = child_access(fan, "p-file", 0);
    printf("content group first: event %d\n", wait_event(fan, 300));
    efd = perm_read(pre, "pre: open event", c);
    printf("content group while pre waits: event %d\n", wait_event(fan, 300));
    answer(pre, efd, FAN_ALLOW, "pre: answer allow");
    answer(fan, perm_read(fan, "content: open event", c), FAN_ALLOW, "content: answer allow");
    child_done(c, "child two groups");
    close(fan);
    c = child_access(pre, "p-file", 0);
    efd = perm_read(pre, "pre: open event", c);
    respond(pre, efd, FAN_ALLOW | (EIO << 24), "allow with errno");
    respond(pre, efd, DENY_ERRNO(ENOENT), "deny ENOENT");
    answer(pre, efd, DENY_ERRNO(EIO), "deny EIO");
    child_done(c, "child denied with EIO");
    close(pre);
    // exec: OPEN_EXEC_PERM、それから OPEN_PERM (このプログラムを写したもの)
    {
        int in = open(self, O_RDONLY), out = open(prog, O_WRONLY | O_CREAT | O_TRUNC, 0755);
        char buf[65536];
        ssize_t k;
        while (in >= 0 && out >= 0 && (k = read(in, buf, sizeof buf)) > 0)
            write(out, buf, k);
        close(in);
        close(out);
    }
    fan = fan_init(FAN_CLASS_CONTENT | FAN_NONBLOCK, O_RDONLY);
    printf("mark exec perms: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN_EXEC_PERM | FAN_OPEN_PERM, AT_FDCWD, prog)));
    for (int deny = 0; deny < 2; deny++) {
        c = fork();
        if (c == 0) {
            close(fan);
            execl(prog, prog, "--noop", (char *)NULL);
            _exit(errno);
        }
        answer(fan, perm_read(fan, "exec: first event", c), deny ? FAN_DENY : FAN_ALLOW, deny ? "answer deny" : "answer allow");
        if (!deny)
            answer(fan, perm_read(fan, "exec: second event", c), FAN_ALLOW, "answer allow");
        child_done(c, deny ? "child exec denied" : "child exec allowed");
    }
    close(fan);
    exec_events(prog);
    unlink(prog);
    tmpfile_events();
    // 開いたときに許しを待つグループがなかった口は、あとで印が置かれても読む許しを聞かない。開きなおせば聞く
    int old = open(f, O_RDONLY);
    fan = fan_init(FAN_CLASS_CONTENT | FAN_NONBLOCK, O_RDONLY);
    fan_mark(fan, FAN_MARK_ADD, FAN_ACCESS_PERM, AT_FDCWD, f);
    c = fork();
    if (c == 0) {
        close(fan);
        char x;
        _exit(read(old, &x, 1) == 1 ? 0 : errno);
    }
    allow_all(fan, "read on fd opened before", c, 300);
    child_done(c, "child read old fd");
    close(old);
    c = child_access(fan, "p-file", 1);
    allow_all(fan, "read on new fd", c, 300);
    child_done(c, "child read new fd");
    close(fan);
    unlink(f);
    rmdir(d);
}

// FID で知らせるもの: ハンドルは前に name_to_handle_at (AT_HANDLE_FID) でとったものの名前で、fsid はためすディレクトリの
// statfs の f_fsid とくらべて出す (どちらも Linux と aios で値がちがう)
static struct {
    char label[16];
    int type;
    unsigned bytes;
    unsigned char h[128];
} known[40];
static int nknown;
static int dirfsid[2];

static void know(const char *label, const char *name) {
    char p[300];
    path(p, name);
    struct {
        struct file_handle fh;
        unsigned char b[128];
    } h;
    h.fh.handle_bytes = 128;
    int mnt;
    if (syscall(SYS_name_to_handle_at, AT_FDCWD, p, &h.fh, &mnt, AT_HANDLE_FID) < 0) {
        printf("FAIL handle %s: %s\n", label, err(-1));
        return;
    }
    if (nknown == 40)
        return;
    snprintf(known[nknown].label, sizeof known[nknown].label, "%s", label);
    known[nknown].type = h.fh.handle_type;
    known[nknown].bytes = h.fh.handle_bytes;
    memcpy(known[nknown].h, h.fh.f_handle, h.fh.handle_bytes);
    nknown++;
}

static const char *fh_name(struct file_handle *fh) {
    for (int i = nknown - 1; i >= 0; i--)
        if (known[i].type == fh->handle_type && known[i].bytes == fh->handle_bytes && !memcmp(known[i].h, fh->f_handle, fh->handle_bytes))
            return known[i].label;
    return "?";
}

// FID のできごとを読んで 1 行に (fan は O_NONBLOCK)。ほかのプロセスのもの (ファイルシステムの印) は捨てる
static void fid_drain(int fan, const char *label) {
    char out[4000], buf[8192];
    out[0] = 0;
    int k = 0;
    for (;;) {
        ssize_t n = read(fan, buf, sizeof buf);
        if (n <= 0)
            break;
        struct fanotify_event_metadata *m = (void *)buf;
        for (; FAN_EVENT_OK(m, n); m = FAN_EVENT_NEXT(m, n)) {
            if (m->fd >= 0)
                close(m->fd);
            if (m->pid != getpid())
                continue;
            char o[800], ms[200];
            maskstr(ms, sizeof ms, m->mask);
            snprintf(o, sizeof o, "[%s%s", ms, m->fd == FAN_NOFD ? "" : " fd!");
            unsigned char *p = (unsigned char *)m + m->metadata_len, *end = (unsigned char *)m + m->event_len;
            while (p + sizeof(struct fanotify_event_info_header) <= end) {
                struct fanotify_event_info_header *h = (void *)p;
                if (h->len < sizeof *h || p + h->len > end) {
                    snprintf(o + strlen(o), sizeof o - strlen(o), " badlen");
                    p = end;
                    break;
                }
                static const char *types[] = {[1] = "fid", [2] = "dfid_name", [3] = "dfid", [10] = "old", [12] = "new"};
                const char *tn = h->info_type < 13 && types[h->info_type] ? types[h->info_type] : NULL;
                if (tn) {
                    struct fanotify_event_info_fid *f = (void *)p;
                    struct file_handle *fh = (void *)f->handle;
                    int named = h->info_type == 2 || h->info_type == 10 || h->info_type == 12;
                    const char *name = named ? (const char *)fh->f_handle + fh->handle_bytes : "";
                    unsigned want = (20 + fh->handle_bytes + (named ? strlen(name) + 1 : 0) + 3) & ~3u;
                    int z[2] = {0, 0};
                    const char *fs = !memcmp(&f->fsid, dirfsid, 8) ? "" : !memcmp(&f->fsid, z, 8) ? " fsid=0" : " fsid=?";
                    snprintf(o + strlen(o), sizeof o - strlen(o), " %s:%s%s%s%s%s", tn, fh_name(fh), named ? "/" : "", name, fs,
                             want == h->len ? "" : " len?");
                } else
                    snprintf(o + strlen(o), sizeof o - strlen(o), " type%d(len %u)", h->info_type, h->len);
                p += h->len;
            }
            snprintf(o + strlen(o), sizeof o - strlen(o), "%s]", p == end ? "" : " extra");
            if (k++ < 16)
                snprintf(out + strlen(out), sizeof out - strlen(out), "%s%s", out[0] ? " " : "", o);
        }
    }
    if (k > 16)
        snprintf(out + strlen(out), sizeof out - strlen(out), " ... (%d)", k);
    printf("%s: %s\n", label, out[0] ? out : "none");
}

static void fid_run(const char *g, unsigned flags) {
    char d[300], p[300], q[300], l[200];
    nknown = 0;
    know("top", "");
    path(d, "fdir");
    mkdir(d, 0755);
    know("dir", "fdir");
    int fan = fan_init(flags | FAN_NONBLOCK | FAN_CLOEXEC, O_RDONLY);
    if (fan < 0) {
        printf("%s: init %s\n", g, err(fan));
        rmdir(d);
        return;
    }
    uint64_t m = FAN_CREATE | FAN_DELETE | FAN_MOVED_FROM | FAN_MOVED_TO | FAN_ATTRIB | FAN_MODIFY | FAN_CLOSE_WRITE | FAN_OPEN |
                 FAN_DELETE_SELF | FAN_MOVE_SELF | FAN_ONDIR | FAN_EVENT_ON_CHILD;
    if (flags & FAN_REPORT_NAME)
        m |= FAN_RENAME;
    printf("%s: mark dir %s\n", g, err(fan_mark(fan, FAN_MARK_ADD, m, AT_FDCWD, d)));
#define STEP(what) (snprintf(l, sizeof l, "%s %s", g, what), fid_drain(fan, l))
    // ディレクトリの印 (中のものも): 作って書く (CREATE と、子の OPEN、MODIFY、CLOSE_WRITE)
    path(p, "fdir/a");
    int fd = open(p, O_WRONLY | O_CREAT | O_EXCL, 0644);
    know("a", "fdir/a");
    write(fd, "x", 1);
    close(fd);
    STEP("create a");
    chmod(p, 0600);
    truncate(p, 0);
    STEP("chmod, truncate a");
    path(q, "fdir/s");
    mkdir(q, 0755);
    know("s", "fdir/s");
    chmod(d, 0755);
    STEP("mkdir s, chmod dir");
    path(q, "fdir/b");
    rename(p, q);
    STEP("rename a b");
    path(p, "fdir/s/c");
    rename(q, p);
    STEP("rename b s/c");
    unlink(p);
    path(q, "fdir/s");
    rmdir(q);
    STEP("unlink s/c, rmdir s");
    path(p, "fdir/l");
    symlink("a", p);
    know("l", "fdir/l");
    unlink(p);
    STEP("symlink l, unlink l");
    path(p, "fdir/t");
    path(q, "fdir/u");
    close(open(p, O_WRONLY | O_CREAT, 0644));
    know("t", "fdir/t");
    STEP("creat t");
    link(p, q);
    unlink(q);
    unlink(p);
    STEP("link t u, unlink u t");
    rmdir(d);
    STEP("rmdir dir");
    close(fan);

    // そのものの印 (ディレクトリでないもの: DIR_FID のグループは親と名前つき)
    path(p, "ff");
    touch("ff");
    know("ff", "ff");
    fan = fan_init(flags | FAN_NONBLOCK | FAN_CLOEXEC, O_RDONLY);
    printf("%s: mark file %s\n", g, err(fan_mark(fan, FAN_MARK_ADD, FAN_ATTRIB | FAN_MODIFY | FAN_CLOSE_WRITE | FAN_DELETE_SELF | FAN_MOVE_SELF, AT_FDCWD, p)));
    snprintf(l, sizeof l, "%s fdinfo", g);
    fdinfo(fan, l);
    truncate(p, 1);
    chmod(p, 0600);
    STEP("truncate, chmod ff");
    path(q, "fg");
    rename(p, q);
    STEP("rename ff fg");
    unlink(q);
    STEP("unlink fg");
    close(fan);

    // 名前を変える (FAN_RENAME): 新しいディレクトリだけの印と、ファイルシステムの印
    if (flags & FAN_REPORT_NAME) {
        path(p, "rx");
        mkdir(p, 0755);
        path(p, "ry");
        mkdir(p, 0755);
        know("rx", "rx");
        know("ry", "ry");
        fan = fan_init(flags | FAN_NONBLOCK | FAN_CLOEXEC, O_RDONLY);
        printf("%s: mark new dir %s\n", g, err(fan_mark(fan, FAN_MARK_ADD, FAN_RENAME | FAN_ONDIR, AT_FDCWD, p)));
        int sb = fan_init(flags | FAN_NONBLOCK | FAN_CLOEXEC, O_RDONLY);
        printf("%s: mark fs %s\n", g, err(fan_mark(sb, FAN_MARK_ADD | FAN_MARK_FILESYSTEM, FAN_RENAME | FAN_CREATE | FAN_ONDIR, AT_FDCWD, dir)));
        path(p, "rx/f");
        touch("rx/f");
        know("f", "rx/f");
        path(q, "ry/g");
        rename(p, q);
        path(p, "rx/sub");
        mkdir(p, 0755);
        know("sub", "rx/sub");
        path(q, "ry/sub2");
        rename(p, q);
        STEP("rename rx/f ry/g, rx/sub ry/sub2 (new dir)");
        snprintf(l, sizeof l, "%s rename (fs)", g);
        fid_drain(sb, l);
        close(sb);
        close(fan);
        path(q, "ry/g");
        unlink(q);
        path(q, "ry/sub2");
        rmdir(q);
        path(p, "rx");
        rmdir(p);
        path(p, "ry");
        rmdir(p);
    }
#undef STEP
}

static void fids(void) {
    struct statfs sf;
    if (statfs(dir, &sf) < 0) {
        printf("FAIL statfs: %s\n", err(-1));
        return;
    }
    memcpy(dirfsid, &sf.f_fsid, 8);
    printf("fsid zero: %d\n", !dirfsid[0] && !dirfsid[1]);
    static const struct {
        const char *name;
        unsigned flags;
    } cfg[] = {
        {"fid", FAN_REPORT_FID},
        {"dfid", FAN_REPORT_DIR_FID},
        {"dfid|fid", FAN_REPORT_DIR_FID | FAN_REPORT_FID},
        {"dfid_name", FAN_REPORT_DIR_FID | FAN_REPORT_NAME},
        {"dfid_name|fid", FAN_REPORT_DIR_FID | FAN_REPORT_NAME | FAN_REPORT_FID},
        {"target", FAN_REPORT_DIR_FID | FAN_REPORT_NAME | FAN_REPORT_FID | FAN_REPORT_TARGET_FID},
    };
    for (size_t i = 0; i < sizeof cfg / sizeof cfg[0]; i++)
        fid_run(cfg[i].name, cfg[i].flags);
    // f_fsid が 0 のもの (/proc) には inode の印だけ
    int fan = fan_init(FAN_REPORT_FID | FAN_NONBLOCK, O_RDONLY);
    printf("fid mark fs /proc: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_FILESYSTEM, FAN_OPEN, AT_FDCWD, "/proc")));
    printf("fid mark mount /proc: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_MOUNT, FAN_OPEN, AT_FDCWD, "/proc")));
    printf("fid mark inode /proc/self: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN, AT_FDCWD, "/proc/self")));
    printf("fid mark mount create: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_MOUNT, FAN_CREATE, AT_FDCWD, dir)));
    printf("fid mark mount open: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_MOUNT, FAN_OPEN, AT_FDCWD, dir)));
    close(fan);
}

// マウントの知らせ (FAN_REPORT_MNT と FAN_MARK_MNTNS: Linux の mnt_notify の fsnotify_mnt_attach / detach / move)。
// 新しいマウントの namespace の子でする (ほかのマウントがまざらないように)。番号はマウントしたところの statx の
// STATX_MNT_ID_UNIQUE とくらべて名前で出す
static struct {
    uint64_t id;
    char name[16];
} mnts[16];
static int nmnts;

static void mnt_know(const char *p, const char *name) {
    struct statx st;
    if (statx(AT_FDCWD, p, 0, STATX_MNT_ID_UNIQUE, &st) == 0 && nmnts < 16) {
        // マウントでないところ (上のマウントと同じ番号) は名前をつけない
        for (int i = 0; i < nmnts; i++)
            if (mnts[i].id == st.stx_mnt_id)
                return;
        mnts[nmnts].id = st.stx_mnt_id;
        snprintf(mnts[nmnts].name, sizeof mnts[nmnts].name, "%s", name);
        nmnts++;
    }
}

static void mnt_drain(int fan, const char *label) {
    char buf[4096], out[2000];
    out[0] = 0;
    ssize_t n;
    while ((n = read(fan, buf, sizeof buf)) > 0) {
        struct fanotify_event_metadata *m = (void *)buf;
        for (; FAN_EVENT_OK(m, n); m = FAN_EVENT_NEXT(m, n)) {
            char ms[100];
            maskstr(ms, sizeof ms, m->mask);
            snprintf(out + strlen(out), sizeof out - strlen(out), "%s[%s %s fd=%d len=%u", out[0] ? " " : "", ms,
                     m->pid == getpid() ? "self" : m->pid == 0 ? "0" : "other", m->fd, m->event_len);
            for (char *p = (char *)m + m->metadata_len; p + 4 <= (char *)m + m->event_len;) {
                struct fanotify_event_info_header *h = (void *)p;
                const char *who = "?";
                if (h->info_type == FAN_EVENT_INFO_TYPE_MNT && h->len >= 16) {
                    uint64_t id;
                    memcpy(&id, p + 8, 8);
                    for (int i = 0; i < nmnts; i++)
                        if (mnts[i].id == id)
                            who = mnts[i].name;
                }
                snprintf(out + strlen(out), sizeof out - strlen(out), " info %u len %u %s", h->info_type, h->len, who);
                if (!h->len)
                    break;
                p += h->len;
            }
            snprintf(out + strlen(out), sizeof out - strlen(out), "]");
        }
    }
    printf("%s: %s\n", label, out[0] ? out : "none");
}

static void mnt_child(void) {
    char m1[300], m2[300], m3[300], m4[300], m5[300], sub[300], p[300];
    path(m1, "m1");
    path(m2, "m2");
    path(m3, "m3");
    path(m4, "m4");
    path(m5, "m5");
    snprintf(sub, sizeof sub, "%s/sub", m1);
    printf("unshare mnt: %s\n", err(unshare(CLONE_NEWNS)));
    printf("make private: %s\n", err(mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL)));
    printf("init mnt|content: %s\n", err(fan_init(FAN_CLASS_CONTENT | FAN_REPORT_MNT, O_RDONLY)));
    printf("init mnt|fid: %s\n", err(fan_init(FAN_REPORT_MNT | FAN_REPORT_FID, O_RDONLY)));
    printf("init mnt|fd_error: %s\n", err(fan_init(FAN_REPORT_MNT | FAN_REPORT_FD_ERROR, O_RDONLY)));
    int fan = fan_init(FAN_CLASS_NOTIF | FAN_REPORT_MNT | FAN_NONBLOCK, O_RDONLY);
    printf("init mnt: %s\n", fan >= 0 ? "ok" : err(fan));
    int ns = open("/proc/self/ns/mnt", O_RDONLY);
    printf("mark inode on mnt group: %s\n", err(fan_mark(fan, FAN_MARK_ADD, FAN_OPEN, AT_FDCWD, dir)));
    printf("mark mntns open: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_MNTNS, FAN_OPEN, ns, NULL)));
    printf("mark mntns on dir: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_MNTNS, FAN_MNT_ATTACH, AT_FDCWD, dir)));
    printf("mark mntns ondir: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_MNTNS, FAN_MNT_ATTACH | FAN_ONDIR, ns, NULL)));
    printf("mark mntns attach: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_MNTNS, FAN_MNT_ATTACH, ns, NULL)));
    fdinfo(fan, "fdinfo mnt");
    printf("mark mntns detach: %s\n", err(fan_mark(fan, FAN_MARK_ADD | FAN_MARK_MNTNS, FAN_MNT_DETACH, ns, NULL)));
    fdinfo(fan, "fdinfo mnt both");
    mkdir(m1, 0755);
    mkdir(m2, 0755);
    mkdir(m3, 0755);
    mkdir(m4, 0755);
    mkdir(m5, 0755);
    printf("mount m1: %s\n", err(mount("none", m1, "tmpfs", 0, NULL)));
    mnt_know(m1, "m1");
    mnt_drain(fan, "mnt: mount");
    printf("bind m2: %s\n", err(mount(m1, m2, NULL, MS_BIND, NULL)));
    mnt_know(m2, "m2");
    mnt_drain(fan, "mnt: bind");
    mkdir(sub, 0755);
    printf("mount sub: %s\n", err(mount("none", sub, "tmpfs", 0, NULL)));
    mnt_know(sub, "sub");
    mnt_drain(fan, "mnt: sub");
    printf("rbind m3: %s\n", err(mount(m1, m3, NULL, MS_BIND | MS_REC, NULL)));
    mnt_know(m3, "m3");
    snprintf(p, sizeof p, "%s/sub", m3);
    mnt_know(p, "m3/sub");
    mnt_drain(fan, "mnt: rbind");
    printf("move m2 m4: %s\n", err(mount(m2, m4, NULL, MS_MOVE, NULL)));
    mnt_drain(fan, "mnt: move");
    printf("umount m4: %s\n", err(umount2(m4, 0)));
    mnt_drain(fan, "mnt: umount");
    printf("lazy umount m3: %s\n", err(umount2(m3, MNT_DETACH)));
    mnt_drain(fan, "mnt: lazy umount");
    // bind (MS_REC なし) は下のマウント (sub) をつれていかない
    printf("bind m5: %s\n", err(mount(m1, m5, NULL, MS_BIND, NULL)));
    mnt_know(m5, "m5");
    mnt_drain(fan, "mnt: bind tree");
    // 読まないうちのものはまとめない (つけて外す)
    char y[300];
    snprintf(y, sizeof y, "%s/y", m1);
    mkdir(y, 0755);
    printf("mount y: %s\n", err(mount("none", y, "tmpfs", 0, NULL)));
    mnt_know(y, "y");
    printf("umount y: %s\n", err(umount2(y, 0)));
    mnt_drain(fan, "mnt: mount and umount");
    // ほかの namespace (子が unshare したもの) のマウントは知らせない。unshare で写したものも
    pid_t c = fork();
    if (c == 0) {
        close(fan);
        unshare(CLONE_NEWNS);
        umount2(sub, 0);
        mkdir(y, 0755);
        mount("none", y, "tmpfs", 0, NULL);
        _exit(0);
    }
    child_done(c, "other ns child");
    mnt_drain(fan, "mnt: other ns");
    printf("mark remove: %s\n", err(fan_mark(fan, FAN_MARK_REMOVE | FAN_MARK_MNTNS, FAN_MNT_ATTACH | FAN_MNT_DETACH, ns, NULL)));
    printf("umount sub: %s\n", err(umount2(sub, 0)));
    mnt_drain(fan, "mnt: after remove");
    close(fan);
    // root でない人: init はできるが、印は EPERM
    c = fork();
    if (c == 0) {
        setgid(65534);
        setuid(65534);
        int g = fan_init(FAN_CLASS_NOTIF | FAN_REPORT_MNT, O_RDONLY);
        printf("unpriv init mnt: %s\n", g >= 0 ? "ok" : err(g));
        printf("unpriv mark mntns: %s\n", err(fan_mark(g, FAN_MARK_ADD | FAN_MARK_MNTNS, FAN_MNT_ATTACH, ns, NULL)));
        _exit(0);
    }
    child_done(c, "unpriv child");
    close(ns);
}

static void mnts_test(void) {
    pid_t c = fork();
    if (c == 0) {
        mnt_child();
        fflush(stdout);
        _exit(0);
    }
    child_done(c, "mnt child");
    char p[300];
    const char *names[] = {"m1", "m2", "m3", "m4", "m5"};
    for (size_t i = 0; i < sizeof names / sizeof names[0]; i++) {
        path(p, names[i]);
        rmdir(p);
    }
}

// 中身の前の許し (FAN_PRE_ACCESS: Linux 6.14 から。FAN_CLASS_PRE_CONTENT のグループ、HSM を許すファイルシステム
// (SB_I_ALLOW_HSM) だけ)。読む・書く・切りつめる・写すの前に、ファイルのどこか (offset と count: struct
// fanotify_event_info_range) を知らせて答えを待つ。印を置く前に開いた口は知らせない
static int pre_read(int fan, const char *label, pid_t who) {
    struct pollfd pf = {fan, POLLIN, 0};
    if (poll(&pf, 1, 3000) != 1) {
        printf("%s: no event\n", label);
        return -2;
    }
    char buf[512];
    ssize_t n = read(fan, buf, sizeof buf);
    struct fanotify_event_metadata *m = (void *)buf;
    if (n < (ssize_t)sizeof *m) {
        printf("%s: read %s\n", label, err(n));
        return -2;
    }
    char ms[100], p[300], info[200] = "";
    maskstr(ms, sizeof ms, m->mask);
    if (m->fd >= 0)
        fdpath(p, sizeof p, m->fd);
    else
        snprintf(p, sizeof p, "%d", m->fd);
    for (char *r = buf + m->metadata_len; r + 4 <= buf + m->event_len;) {
        uint8_t ty = r[0];
        uint16_t len;
        memcpy(&len, r + 2, 2);
        if (ty == FAN_EVENT_INFO_TYPE_RANGE && len >= 24) {
            uint64_t off, cnt;
            memcpy(&off, r + 8, 8);
            memcpy(&cnt, r + 16, 8);
            snprintf(info + strlen(info), sizeof info - strlen(info), " range %llu %llu", (unsigned long long)off, (unsigned long long)cnt);
        } else
            snprintf(info + strlen(info), sizeof info - strlen(info), " info %d len %d", ty, len);
        if (!len)
            break;
        r += len;
    }
    printf("%s: %zd bytes %s %s fd %s%s\n", label, n, ms, m->pid == who ? "child" : m->pid == getpid() ? "self" : "other", p, info);
    return m->fd;
}

// 来るものにみな FAN_ALLOW で答える (ms のあいだ来なくなるまで)
static void pre_allow_all(int fan, const char *label, pid_t who, int ms) {
    int k = 0;
    while (wait_event(fan, ms) == 1) {
        int fd = pre_read(fan, label, who);
        if (fd == -2)
            break;
        answer(fan, fd, FAN_ALLOW, "  allow");
        k++;
    }
    if (!k)
        printf("%s: none\n", label);
}

// 子の結果は、親の出力とまざらないように、パイプで親に送って、子が終わってから出す
static char cbuf[4096];
static void cpr(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(cbuf + strlen(cbuf), sizeof cbuf - strlen(cbuf), fmt, ap);
    va_end(ap);
}

// fork して、子は fn (結果を cpr で)。親は fan の許しを待つものに answer で答え、子が終わったら子の結果を出す
static pid_t pre_fork(int fan, int *rd) {
    int pp[2];
    pipe(pp);
    pid_t c = fork();
    if (c == 0) {
        close(fan);
        close(pp[0]);
        *rd = pp[1];
        cbuf[0] = 0;
        return 0;
    }
    close(pp[1]);
    *rd = pp[0];
    return c;
}

static void pre_child_end(int wr) {
    write(wr, cbuf, strlen(cbuf));
    close(wr);
    _exit(0);
}

static void pre_done(pid_t c, int rd, const char *label) {
    child_done(c, label);
    char b[4096];
    ssize_t n;
    while ((n = read(rd, b, sizeof b - 1)) > 0) {
        b[n] = 0;
        fputs(b, stdout);
    }
    close(rd);
}

static void pre_child(int old, const char *f, const char *d) {
    char b[256];
    // 印の前に開いた口: 知らせない
    cpr("child: old fd read: %s\n", err(read(old, b, 10)));
    int fd = open(f, O_RDWR);
    cpr("child: open: %s\n", fd >= 0 ? "ok" : err(fd));
    cpr("child: read: %s\n", err(read(fd, b, 10)));
    cpr("child: read 0: %s\n", err(read(fd, b, 0)));
    cpr("child: pread: %s\n", err(pread(fd, b, 5, 100)));
    cpr("child: write: %s\n", err(write(fd, "abc", 3)));
    cpr("child: pwrite: %s\n", err(pwrite(fd, "xy", 2, 150)));
    // 知らせる range のそろえかた (ページの境目をまたぐもの、大きいもの、ファイルの外)
    static char big[10000];
    cpr("child: pread 5000: %s\n", err(pread(fd, b, 10, 5000)));
    cpr("child: pread 4090: %s\n", err(pread(fd, b, 10, 4090)));
    cpr("child: pread big: %s\n", err(pread(fd, big, sizeof big, 0)));
    cpr("child: pwrite 9000: %s\n", err(pwrite(fd, "w", 1, 9000)));
    cpr("child: ftruncate 8192: %s\n", err(ftruncate(fd, 8192)));
    cpr("child: ftruncate 20000: %s\n", err(ftruncate(fd, 20000)));
    cpr("child: ftruncate: %s\n", err(ftruncate(fd, 180)));
    cpr("child: truncate: %s\n", err(truncate(f, 170)));
    int t = open(f, O_WRONLY | O_TRUNC);
    cpr("child: open trunc: %s\n", t >= 0 ? "ok" : err(t));
    if (t >= 0) {
        cpr("child: write trunc fd: %s\n", err(write(t, "0123456789012345678901234567890123456789", 40)));
        close(t);
    }
    int nul = open("/dev/null", O_WRONLY);
    off_t so = 4;
    cpr("child: sendfile: %s\n", err(sendfile(nul, fd, &so, 20)));
    close(nul);
    void *mp = mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, 0);
    cpr("child: mmap: %s\n", mp == MAP_FAILED ? err(-1) : "ok");
    if (mp != MAP_FAILED) {
        cpr("child: touch: %d\n", ((volatile char *)mp)[1]);
        munmap(mp, 4096);
    }
    mp = mmap(NULL, 8192, PROT_READ, MAP_PRIVATE, fd, 4096);
    cpr("child: mmap 4096: %s\n", mp == MAP_FAILED ? err(-1) : "ok");
    if (mp != MAP_FAILED)
        munmap(mp, 8192);
    int dfd = open(d, O_RDONLY | O_DIRECTORY);
    cpr("child: getdents: %s\n", err(syscall(SYS_getdents64, dfd, b, sizeof b) > 0 ? 0 : -1));
    close(dfd);
    close(fd);
}

static void pre_access_test(void) {
    char f[300], d[300];
    path(f, "pre-file");
    path(d, "pre-dir");
    mkdir(d, 0755);
    {
        int w = open(f, O_WRONLY | O_CREAT | O_TRUNC, 0644);
        char z[200];
        memset(z, 'z', sizeof z);
        write(w, z, sizeof z);
        close(w);
    }
    int old = open(f, O_RDONLY);
    int pre = fan_init(FAN_CLASS_PRE_CONTENT | FAN_NONBLOCK, O_RDONLY);
    printf("pre: mark pre_access ondir: %s\n", err(fan_mark(pre, FAN_MARK_ADD, FAN_PRE_ACCESS | FAN_ONDIR, AT_FDCWD, d)));
    printf("pre: mark pre_access on dir: %s\n", err(fan_mark(pre, FAN_MARK_ADD, FAN_PRE_ACCESS, AT_FDCWD, d)));
    long r = fan_mark(pre, FAN_MARK_ADD, FAN_PRE_ACCESS | FAN_ACCESS_PERM, AT_FDCWD, f);
    printf("pre: mark pre_access file: %s\n", err(r));
    printf("pre: mark pre_access mount: %s\n", err(fan_mark(pre, FAN_MARK_ADD | FAN_MARK_MOUNT, FAN_PRE_ACCESS, AT_FDCWD, d)));
    printf("pre: mark pre_access filesystem: %s\n", err(fan_mark(pre, FAN_MARK_ADD | FAN_MARK_FILESYSTEM, FAN_PRE_ACCESS, AT_FDCWD, d)));
    fan_mark(pre, FAN_MARK_FLUSH | FAN_MARK_MOUNT, 0, AT_FDCWD, NULL);
    fan_mark(pre, FAN_MARK_FLUSH | FAN_MARK_FILESYSTEM, 0, AT_FDCWD, NULL);
    fan_mark(pre, FAN_MARK_REMOVE, FAN_PRE_ACCESS, AT_FDCWD, d);
    if (r == 0) {
        fdinfo(pre, "pre: fdinfo");
        int rd;
        pid_t c = pre_fork(pre, &rd);
        if (c == 0) {
            pre_child(old, f, d);
            pre_child_end(rd);
        }
        pre_allow_all(pre, "pre: event", c, 1000);
        pre_done(c, rd, "pre: child");
        // ディレクトリの印 (FAN_EVENT_ON_CHILD) は中のファイルを
        char x[300];
        snprintf(x, sizeof x, "%s/x", d);
        int w = open(x, O_WRONLY | O_CREAT | O_TRUNC, 0644);
        write(w, "hello", 5);
        close(w);
        printf("pre: mark pre_access dir on_child: %s\n", err(fan_mark(pre, FAN_MARK_ADD, FAN_PRE_ACCESS | FAN_EVENT_ON_CHILD, AT_FDCWD, d)));
        c = pre_fork(pre, &rd);
        if (c == 0) {
            int fd = open(x, O_RDONLY);
            char b[16];
            cpr("child: read in dir: %s\n", err(read(fd, b, 5)));
            pre_child_end(rd);
        }
        pre_allow_all(pre, "pre: child event", c, 1000);
        pre_done(c, rd, "pre: dir child");
        fan_mark(pre, FAN_MARK_REMOVE, FAN_PRE_ACCESS | FAN_EVENT_ON_CHILD, AT_FDCWD, d);
        unlink(x);
        // errno をつけて許さない: read は EIO、write は ENOSPC。知らせの fd で読んでも知らせない
        c = pre_fork(pre, &rd);
        if (c == 0) {
            int fd = open(f, O_RDWR);
            char b[16];
            cpr("child: denied read: %s\n", err(read(fd, b, 4)));
            cpr("child: denied write: %s\n", err(write(fd, "q", 1)));
            pre_child_end(rd);
        }
        int efd = pre_read(pre, "pre: read event", c);
        if (efd >= 0) {
            char b[8];
            printf("pre: read via event fd: %s\n", err(pread(efd, b, 4, 0)));
        }
        printf("pre: event while answering: %d\n", wait_event(pre, 200));
        answer(pre, efd, DENY_ERRNO(EIO), "pre: deny EIO");
        answer(pre, pre_read(pre, "pre: write event", c), DENY_ERRNO(ENOSPC), "pre: deny ENOSPC");
        pre_done(c, rd, "pre: denied child");
    }
    close(pre);
    close(old);
    unlink(f);
    rmdir(d);
}

int main(int argc, char **argv) {
    // exec のテストで写したもの: --noop はすぐ終わる。--wait は動いたと 1 に書いて、0 が読めるまで待つ。--exec PROG FILE
    // は FILE を O_CLOEXEC で開いてから PROG を exec する
    if (argc > 1 && !strcmp(argv[1], "--noop"))
        return 0;
    if (argc > 1 && !strcmp(argv[1], "--wait")) {
        char c;
        return write(1, "r", 1) == 1 && read(0, &c, 1) >= 0 ? 0 : 1;
    }
    if (argc > 3 && !strcmp(argv[1], "--exec")) {
        open(argv[3], O_RDONLY | O_CLOEXEC);
        execl(argv[2], argv[2], (char *)NULL);
        return errno;
    }
    setvbuf(stdout, NULL, _IOLBF, 0);
    char self[300];
    ssize_t sl = readlink("/proc/self/exe", self, sizeof self - 1);
    self[sl > 0 ? sl : 0] = 0;
    for (int i = 1; i < argc; i++) {
        snprintf(dir, sizeof dir, "%s/.fan", argv[i]);
        mkdir(dir, 0755);
        printf("== %s\n", i == 1 ? "first dir" : "second dir");
        if (i == 1)
            errors();
        events();
        mmap_events();
        perms(self);
        fids();
        mnts_test();
        pre_access_test();
        char p[300];
        path(p, "e-file");
        unlink(p);
        path(p, "e-dir");
        rmdir(p);
        rmdir(dir);
    }
    return 0;
}
