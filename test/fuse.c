// FUSE のテスト (root で: test/ldiff.sh --root fuse /tmp)。libfuse を使わずに /dev/fuse の決まり (fuse.h の 7.x) を
// 話す小さなサーバーを子で動かし、マウントして使う:
//   /dev/fuse の read / write のエラー (マウントの前の EPERM、小さな入れ物、答えの形)、mount のオプションのエラー、
//   INIT、LOOKUP と覚え (entry_valid、attr_valid、0 なら毎回、nodeid 0 の否定の覚え)、GETATTR、
//   OPEN / READ / FLUSH / RELEASE (ページキャッシュと FOPEN_DIRECT_IO)、OPENDIR / READDIR / RELEASEDIR、READLINK、
//   GETXATTR / LISTXATTR、IOCTL、STATFS、ACCESS、エラーの答え、ほかの人 (allow_other なし)、/proc/self/mountinfo、
//   umount したあとの read の ENODEV、サーバーが止まったあとの ENOTCONN、default_permissions でほかの人のマウントの
//   根を stat する前に通る (属性を聞きなおす)、FORGET / BATCH_FORGET (nodeid ごとに、知らせた数が返るか。
//   /proc/sys/vm/drop_caches の 2 で使われていないものを捨てる。umount では返らない)、O_CREAT の CREATE (ENOSYS なら
//   MKNOD と OPEN)、答えないサーバーの umount -f (MNT_FORCE でつながりを切る)、READDIRPLUS (覚えた名前と知らせた数、
//   覚えられないものの FORGET、READDIRPLUS_AUTO でいつ使うか)、mmap (MAP_PRIVATE、FOPEN_DIRECT_IO、MAP_SHARED で書いて
//   WRITE で書き出す: msync、fsync と fdatasync の FSYNC、close の FLUSH、munmap。read / write と同じページ)
// 出すのは、それぞれのシステムコールの答えと、サーバーが受けとった要求 (受けとった順)。引数はマウントするところを
// 作るディレクトリ
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/epoll.h>
#include <sys/mount.h>
#include <sys/select.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/sysmacros.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <grp.h>
#include <sys/xattr.h>
#include <linux/capability.h>
#include <linux/fs.h>
#include <linux/loop.h>
#include <unistd.h>

// ---- fuse.h (7.47) のうち使うもの ----
enum {
    LOOKUP = 1, FORGET = 2, GETATTR = 3, SETATTR = 4, READLINK = 5, MKNOD = 8, OPEN = 14, READ = 15, WRITE = 16, STATFS = 17,
    RELEASE = 18, FSYNC = 20, SETXATTR = 21, GETXATTR = 22, LISTXATTR = 23, REMOVEXATTR = 24, FLUSH = 25, INIT = 26, OPENDIR = 27,
    READDIR = 28, RELEASEDIR = 29, ACCESS = 34, CREATE = 35, INTERRUPT = 36, BMAP = 37, DESTROY = 38, IOCTL = 39, POLL = 40,
    BATCH_FORGET = 42, NOTIFY_REPLY = 41, READDIRPLUS = 44, LSEEK = 46, SYNCFS = 50, STATX = 52,
};
#define FOPEN_DIRECT_IO (1 << 0)
#define FOPEN_KEEP_CACHE (1 << 1)
#define DO_READDIRPLUS (1 << 13)
#define READDIRPLUS_AUTO (1 << 14)
#define WRITEBACK_CACHE (1 << 16)
#define POSIX_ACL (1 << 20)
#define SETXATTR_EXT (1u << 29)
#define INIT_EXT (1u << 30)
// flags2 (INIT_EXT のとき): 64 ビットの印の上の 32 ビット
#define HAS_SYNCFS2 (1u << 12)

struct in_header {
    uint32_t len, opcode;
    uint64_t unique, nodeid;
    uint32_t uid, gid, pid;
    uint16_t total_extlen, padding;
};
struct out_header {
    uint32_t len;
    int32_t error;
    uint64_t unique;
};
struct fattr {
    uint64_t ino, size, blocks, atime, mtime, ctime;
    uint32_t atimensec, mtimensec, ctimensec, mode, nlink, uid, gid, rdev, blksize, flags;
};
struct entry_out {
    uint64_t nodeid, generation, entry_valid, attr_valid;
    uint32_t entry_valid_nsec, attr_valid_nsec;
    struct fattr attr;
};
struct attr_out {
    uint64_t attr_valid;
    uint32_t attr_valid_nsec, dummy;
    struct fattr attr;
};
struct getattr_in {
    uint32_t getattr_flags, dummy;
    uint64_t fh;
};
struct open_in {
    uint32_t flags, open_flags;
};
struct open_out {
    uint64_t fh;
    uint32_t open_flags;
    int32_t backing_id;
};
struct read_in {
    uint64_t fh, offset;
    uint32_t size, read_flags;
    uint64_t lock_owner;
    uint32_t flags, padding;
};
struct write_in {
    uint64_t fh, offset;
    uint32_t size, write_flags;
    uint64_t lock_owner;
    uint32_t flags, padding;
};
struct write_out {
    uint32_t size, padding;
};
struct setattr_in {
    uint32_t valid, padding;
    uint64_t fh, size, lock_owner, atime, mtime, ctime;
    uint32_t atimensec, mtimensec, ctimensec, mode, unused4, uid, gid, unused5;
};
struct fsync_in {
    uint64_t fh;
    uint32_t fsync_flags, padding;
};
struct release_in {
    uint64_t fh;
    uint32_t flags, release_flags;
    uint64_t lock_owner;
};
struct flush_in {
    uint64_t fh;
    uint32_t unused, padding;
    uint64_t lock_owner;
};
struct setxattr_in {
    uint32_t size, flags;
};
struct getxattr_in {
    uint32_t size, padding;
};
struct getxattr_out {
    uint32_t size, padding;
};
struct access_in {
    uint32_t mask, padding;
};
struct init_in {
    uint32_t major, minor, max_readahead, flags, flags2, unused[11];
};
struct init_out {
    uint32_t major, minor, max_readahead, flags;
    uint16_t max_background, congestion_threshold;
    uint32_t max_write, time_gran;
    uint16_t max_pages, map_alignment;
    uint32_t flags2, max_stack_depth;
    uint16_t request_timeout, unused[11];
};
struct kstatfs {
    uint64_t blocks, bfree, bavail, files, ffree;
    uint32_t bsize, namelen, frsize, padding, spare[6];
};
struct ioctl_in {
    uint64_t fh;
    uint32_t flags, cmd;
    uint64_t arg;
    uint32_t in_size, out_size;
};
struct ioctl_out {
    int32_t result;
    uint32_t flags, in_iovs, out_iovs;
};
struct dirent_hdr {
    uint64_t ino, off;
    uint32_t namelen, type;
};

// サーバーの知らせ (out_header の unique が 0、error が番号)
enum { N_POLL = 1, N_INVAL_INODE = 2, N_INVAL_ENTRY = 3, N_STORE = 4, N_RETRIEVE = 5, N_DELETE = 6, N_RESEND = 7, N_INC_EPOCH = 8, N_PRUNE = 9 };
#define EXPIRE_ONLY (1 << 0)
#define UNIQUE_RESEND (1ULL << 63)
struct notify_retrieve_in {
    uint64_t dummy1, offset;
    uint32_t size, dummy2;
    uint64_t dummy3, dummy4;
};
struct poll_in {
    uint64_t fh, kh;
    uint32_t flags, events;
};
struct poll_out {
    uint32_t revents, padding;
};

static const char *opname(uint32_t op) {
    static const char *n[] = {
        [LOOKUP] = "LOOKUP", [FORGET] = "FORGET", [GETATTR] = "GETATTR", [SETATTR] = "SETATTR", [READLINK] = "READLINK",
        [MKNOD] = "MKNOD", [CREATE] = "CREATE",
        [OPEN] = "OPEN", [READ] = "READ", [WRITE] = "WRITE", [STATFS] = "STATFS", [RELEASE] = "RELEASE", [FSYNC] = "FSYNC",
        [SETXATTR] = "SETXATTR", [GETXATTR] = "GETXATTR", [LISTXATTR] = "LISTXATTR", [REMOVEXATTR] = "REMOVEXATTR",
        [FLUSH] = "FLUSH", [INIT] = "INIT",
        [OPENDIR] = "OPENDIR", [READDIR] = "READDIR", [RELEASEDIR] = "RELEASEDIR", [ACCESS] = "ACCESS",
        [INTERRUPT] = "INTERRUPT", [DESTROY] = "DESTROY", [IOCTL] = "IOCTL", [POLL] = "POLL", [NOTIFY_REPLY] = "NOTIFY_REPLY", [BATCH_FORGET] = "BATCH_FORGET",
        [READDIRPLUS] = "READDIRPLUS", [LSEEK] = "LSEEK", [STATX] = "STATX", [BMAP] = "BMAP", [SYNCFS] = "SYNCFS",
    };
    static char b[16];
    if (op < sizeof n / sizeof n[0] && n[op])
        return n[op];
    snprintf(b, sizeof b, "op%u", op);
    return b;
}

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
    case EIO: return "EIO";
    case EACCES: return "EACCES";
    case ENODATA: return "ENODATA";
    case ERANGE: return "ERANGE";
    case ENOTTY: return "ENOTTY";
    case ENOTCONN: return "ENOTCONN";
    case ECONNABORTED: return "ECONNABORTED";
    case ENODEV: return "ENODEV";
    case EAGAIN: return "EAGAIN";
    case ENOSYS: return "ENOSYS";
    case EROFS: return "EROFS";
    case EISDIR: return "EISDIR";
    case EBUSY: return "EBUSY";
    case ECONNREFUSED: return "ECONNREFUSED";
    case EOPNOTSUPP: return "EOPNOTSUPP";
    }
    snprintf(b, sizeof b, "errno %d", errno);
    return b;
}

// ---- サーバーの受けた要求の記録 (親と子で分けあう) ----
// 記録できる行の数 (こえた行は捨てる。足りないと、あとの段のサーバーの行が見えなくなる)
#define LOG_MAX 4096
struct shared {
    volatile int n;
    volatile int barriers;
    char line[LOG_MAX][200];
    // nodeid ごとの、LOOKUP で知らせた数と FORGET / BATCH_FORGET で返った数 (返るときはキャッシュしだいなので、
    // 受けた順には出さず、親が forgets で出す)。bad_forget は形のおかしい FORGET の数
    volatile long looked[16], forgot[16];
    volatile int bad_forget;
    // CREATE に ENOSYS と答える
    volatile int no_create;
    // 答えない LOOKUP (hang) を受けた
    volatile int hung;
    // dir (4) の READDIRPLUS に、覚えられないもの (nodeid 0、根の nodeid、おかしな属性、名前の中の NUL) と、そのあとの
    // ふつうのもの (late) を足す
    volatile int plus_bad;
    // 1: 次の READ に答えずに知らせ RESEND を書く。2: 送りなおされた READ を待つ
    volatile int resend;
    // POLL の答え (poll_err が 0 でなければそのエラー)。poll_wake なら、起こしを頼まれたら少し待ってから読めるように
    // して NOTIFY_POLL で起こす。kh は最後の POLL のもの、polls は POLL の数
    volatile uint32_t poll_rev;
    volatile int poll_err, poll_wake, polls;
    volatile uint64_t kh;
    // INIT で答える max_background と congestion_threshold (0 なら前のまま)
    volatile uint16_t init_bg, init_cong;
    // 書き戻しのキャッシュの段: SETATTR に答える (ほかの段は ENOSYS のまま)
    volatile int wb;
    // fuseblk の段: BMAP と SYNCFS の答えのエラー (0 なら答える)
    volatile int bmap_err, syncfs_err;
};
static struct shared *sh;

static void logf_(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
static void logf_(const char *fmt, ...) {
    if (sh->n >= LOG_MAX)
        return;
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(sh->line[sh->n], sizeof sh->line[0], fmt, ap);
    va_end(ap);
    __sync_synchronize();
    sh->n++;
}

// ---- サーバーのファイル (決まったもの) ----
struct node {
    uint64_t id;
    uint64_t parent;
    const char *name;
    uint32_t mode;
    const char *data;
    uint32_t size;
    uint32_t valid; // entry_valid と attr_valid (秒)
    uint32_t open_flags;
    int open_err;
};
static char big[20000];
// mmap の段で、MAP_SHARED の写しから書き出される (WRITE) もの
static char mapw[16384] = "mapped data\n";
// 先読みの段で読む (100 ページと 100 バイト。ページごとに A から Z)
static char rabuf[409700];
static struct node nodes[] = {
    {1, 0, "", 040755, NULL, 0, 100, 0, 0},
    {2, 1, "hello", 0100644, "hello, fuse\n", 12, 100, 0, 0},
    {3, 1, "big", 0100444, big, sizeof big, 100, FOPEN_DIRECT_IO, 0},
    {4, 1, "dir", 040750, NULL, 0, 100, 0, 0},
    {5, 4, "a", 0100600, "A\n", 2, 100, 0, 0},
    {6, 1, "link", 0120777, "hello", 5, 100, 0, 0},
    {7, 1, "eio", 0100644, "", 0, 100, 0, -EIO},
    {8, 1, "vol", 0100644, "v\n", 2, 0, 0, 0},
    {9, 1, "keep", 0100644, "kept\n", 5, 100, FOPEN_KEEP_CACHE, 0},
    {10, 1, "mapw", 0100644, mapw, 12, 100, 0, 0},
    {11, 1, "ra", 0100444, rabuf, sizeof rabuf, 100, 0, 0},
    // CREATE と MKNOD で作るもの (11 から)
    {0}, {0}, {0}, {0},
};
static int nnodes = 11;
#define NNODES nnodes

static struct node *node_of(uint64_t id) {
    for (int i = 0; i < NNODES; i++)
        if (nodes[i].id == id)
            return &nodes[i];
    return NULL;
}

// 属性の持ち主 (default_permissions の段では、root でない人がマウントしたときのように 65534)
static uint32_t attr_uid;
// INIT の答えの flags (readdirplus の段で DO_READDIRPLUS と READDIRPLUS_AUTO) と flags2 (0 でなければ INIT_EXT も)
static uint32_t init_flags, init_flags2;

static void fill_attr(struct fattr *a, struct node *n) {
    memset(a, 0, sizeof *a);
    a->ino = n->id;
    a->size = (n->mode & S_IFMT) == S_IFDIR ? 4096 : n->size;
    a->blocks = (a->size + 511) / 512;
    a->atime = 1700000000;
    a->mtime = 1700000100 + n->id;
    a->ctime = 1700000200;
    a->mode = n->mode;
    a->nlink = (n->mode & S_IFMT) == S_IFDIR ? 2 : 1;
    a->uid = attr_uid;
    a->gid = attr_uid;
    a->blksize = n->id == 3 ? 8192 : 0;
}

static int devfd;

static void reply(uint64_t unique, int error, const void *data, size_t len) {
    char buf[70000];
    struct out_header *oh = (struct out_header *)buf;
    oh->len = sizeof *oh + len;
    oh->error = error;
    oh->unique = unique;
    if (len)
        memcpy(buf + sizeof *oh, data, len);
    if (write(devfd, buf, oh->len) < 0)
        logf_("  reply write: %s", err(-1));
}

static const char *whom(struct in_header *h) {
    if (h->pid == (uint32_t)getppid())
        return "client";
    if (h->pid == 0)
        return "kernel";
    return "other";
}

// ---- POSIX ACL の xattr (Linux の posix_acl_xattr_header と posix_acl_xattr_entry。版 2) ----
struct acl_ent {
    uint16_t tag, perm;
    uint32_t id;
};
enum { ACL_UO = 1, ACL_U = 2, ACL_GO = 4, ACL_G = 8, ACL_M = 0x10, ACL_O = 0x20 };

static size_t acl_make(char *b, uint32_t ver, const struct acl_ent *e, int n) {
    memcpy(b, &ver, 4);
    memcpy(b + 4, e, n * sizeof *e);
    return 4 + n * sizeof *e;
}

// 1 行に: 版のあとに tag/perm/id (tag は 16 進、perm は 8 進、id は 10 進で -1 は ACL_UNDEFINED_ID)
static const char *acl_str(const char *b, size_t n) {
    static char s[2][200];
    static int k;
    k ^= 1;
    char *p = s[k];
    int room = sizeof s[k], w = 0;
    if (n < 4) {
        snprintf(p, room, "(%zu bytes)", n);
        return p;
    }
    uint32_t ver;
    memcpy(&ver, b, 4);
    w += snprintf(p + w, room - w, "v%u", ver);
    for (size_t o = 4; o + 8 <= n && w < room - 24; o += 8) {
        struct acl_ent e;
        memcpy(&e, b + o, 8);
        w += snprintf(p + w, room - w, " %x/%o/%d", e.tag, e.perm, (int)e.id);
    }
    if ((n - 4) % 8)
        snprintf(p + w, room - w, " +%zu", (n - 4) % 8);
    return p;
}

// サーバーの持つ hello (2) の system.posix_acl_access (はじめは acl_init。SETXATTR で変わり、REMOVEXATTR で消える)。
// keep (9) は版のちがうもの、vol (8) は長さの半端なものを答える
static const struct acl_ent acl_init[] = {{ACL_UO, 6, 0}, {ACL_U, 6, 1000}, {ACL_GO, 4, 5}, {ACL_M, 6, 9}, {ACL_O, 4, 7}};
static char acl_hello[256];
static size_t acl_hello_len;
static int acl_loaded;

static void acl_load(void) {
    if (!acl_loaded) {
        acl_loaded = 1;
        acl_hello_len = acl_make(acl_hello, 2, acl_init, 5);
    }
}

// 1 つの要求に答える。0 なら続ける、1 なら終わり
static int serve_one(char *buf, ssize_t n) {
    struct in_header *h = (struct in_header *)buf;
    void *arg = buf + sizeof *h;
    if (n < (ssize_t)sizeof *h || h->len != n) {
        logf_("bad read %zd len %u", n, n >= (ssize_t)sizeof *h ? h->len : 0);
        return 1;
    }
    struct node *nd = node_of(h->nodeid);
    // RESEND: READ に答えずに知らせ RESEND を書くと、答えていない要求が unique に UNIQUE_RESEND をつけて送りなおされる
    // (知らせがしくじれば、待たせずにふつうに答える)
    if (h->opcode == READ && sh->resend == 1) {
        struct out_header oh = {sizeof oh, N_RESEND, 0};
        ssize_t w = write(devfd, &oh, sizeof oh);
        logf_("READ %llu held, notify RESEND: %s", (unsigned long long)h->nodeid, err(w));
        sh->resend = w < 0 ? 0 : 2;
        if (w >= 0)
            return 0;
    }
    if (h->opcode == READ && sh->resend == 2) {
        sh->resend = 0;
        logf_("READ %llu sent again, UNIQUE_RESEND %s", (unsigned long long)h->nodeid, h->unique & UNIQUE_RESEND ? "set" : "not set");
    }
    switch (h->opcode) {
    case NOTIFY_REPLY: {
        // RETRIEVE の答え (この要求には答えない)
        struct notify_retrieve_in *r = arg;
        const char *d = (const char *)(r + 1);
        const char *nl = memchr(d, '\n', r->size);
        logf_("NOTIFY_REPLY %llu unique %#llx offset %llu size %u len %zd (%s) %.*s", (unsigned long long)h->nodeid,
              (unsigned long long)h->unique, (unsigned long long)r->offset, r->size, n - (ssize_t)sizeof *h - (ssize_t)sizeof *r, whom(h),
              nl ? (int)(nl - d) : (int)r->size, d);
        return 0;
    }
    case LOOKUP: {
        const char *name = arg;
        if (!strcmp(name, "__barrier")) {
            sh->barriers++;
            reply(h->unique, -ENOENT, NULL, 0);
            return 0;
        }
        logf_("LOOKUP %llu %s (%s uid %u gid %u)", (unsigned long long)h->nodeid, name, whom(h), h->uid, h->gid);
        if (!strcmp(name, "hang")) {
            // 答えない (umount -f で切れるまで待たせる)
            sh->hung = 1;
            __sync_synchronize();
            return 0;
        }
        if (!strcmp(name, "neg")) {
            struct entry_out e = {0};
            e.entry_valid = 100;
            reply(h->unique, 0, &e, sizeof e);
            return 0;
        }
        if (!strcmp(name, "short")) {
            // 短すぎる答え (entry_out の半分): 書いた人に EINVAL、待っている人に EIO
            struct entry_out e = {0};
            reply(h->unique, 0, &e, sizeof e / 2);
            return 0;
        }
        for (int i = 0; i < NNODES; i++)
            if (nodes[i].parent == h->nodeid && !strcmp(nodes[i].name, name)) {
                struct entry_out e = {0};
                e.nodeid = nodes[i].id;
                e.entry_valid = e.attr_valid = nodes[i].valid;
                fill_attr(&e.attr, &nodes[i]);
                sh->looked[e.nodeid]++;
                reply(h->unique, 0, &e, sizeof e);
                return 0;
            }
        reply(h->unique, -ENOENT, NULL, 0);
        return 0;
    }
    case GETATTR: {
        struct getattr_in *g = arg;
        logf_("GETATTR %llu flags %u (%s)", (unsigned long long)h->nodeid, g->getattr_flags, whom(h));
        if (!nd)
            return reply(h->unique, -ENOENT, NULL, 0), 0;
        struct attr_out a = {0};
        a.attr_valid = nd->valid;
        fill_attr(&a.attr, nd);
        reply(h->unique, 0, &a, sizeof a);
        return 0;
    }
    case CREATE:
    case MKNOD: {
        // CREATE は create_in (flags、mode、umask、open_flags)、MKNOD は mknod_in (mode、rdev、umask、padding)。そのあとに名前。
        // 答えは entry_out (CREATE はそのあとに open_out)
        uint32_t *in = arg;
        const char *name = (const char *)arg + 16;
        if (h->opcode == CREATE)
            logf_("CREATE %llu %s flags %#x mode %o umask %o open_flags %u (%s uid %u gid %u)", (unsigned long long)h->nodeid, name,
                  in[0], in[1], in[2], in[3], whom(h), h->uid, h->gid);
        else
            logf_("MKNOD %llu %s mode %o rdev %u umask %o (%s uid %u gid %u)", (unsigned long long)h->nodeid, name, in[0], in[1],
                  in[2], whom(h), h->uid, h->gid);
        if (h->opcode == CREATE && sh->no_create)
            return reply(h->unique, -ENOSYS, NULL, 0), 0;
        int exists = !strcmp(name, "neg");
        for (int i = 0; i < NNODES; i++)
            exists |= nodes[i].parent == h->nodeid && !strcmp(nodes[i].name, name);
        if (exists || nnodes >= (int)(sizeof nodes / sizeof nodes[0]))
            return reply(h->unique, exists ? -EEXIST : -ENOSPC, NULL, 0), 0;
        struct node *c = &nodes[nnodes++];
        *c = (struct node){(uint64_t)nnodes, h->nodeid, strdup(name), h->opcode == CREATE ? in[1] : in[0], "", 0, 100, 0, 0};
        struct {
            struct entry_out e;
            struct open_out o;
        } r = {0};
        r.e.nodeid = c->id;
        r.e.entry_valid = r.e.attr_valid = c->valid;
        fill_attr(&r.e.attr, c);
        r.o.fh = 1000 + c->id;
        sh->looked[c->id]++;
        reply(h->unique, 0, &r, h->opcode == CREATE ? sizeof r : sizeof r.e);
        return 0;
    }
    case OPEN:
    case OPENDIR: {
        struct open_in *o = arg;
        logf_("%s %llu flags %#x open_flags %#x", opname(h->opcode), (unsigned long long)h->nodeid, o->flags, o->open_flags);
        if (nd && nd->open_err)
            return reply(h->unique, nd->open_err, NULL, 0), 0;
        struct open_out r = {0};
        r.fh = 1000 + h->nodeid;
        r.open_flags = nd ? nd->open_flags : 0;
        reply(h->unique, 0, &r, sizeof r);
        return 0;
    }
    case READ: {
        struct read_in *r = arg;
        logf_("READ %llu fh %llu off %llu size %u flags %#x", (unsigned long long)h->nodeid, (unsigned long long)r->fh,
              (unsigned long long)r->offset, r->size, r->flags);
        if (!nd || !nd->data)
            return reply(h->unique, -EIO, NULL, 0), 0;
        size_t len = 0;
        if (r->offset < nd->size)
            len = nd->size - r->offset < r->size ? nd->size - r->offset : r->size;
        reply(h->unique, 0, nd->data + (len ? r->offset : 0), len);
        return 0;
    }
    case WRITE: {
        // mapw だけ書ける (中身は改行の前まで出す)
        struct write_in *w = arg;
        const char *d = (const char *)(w + 1);
        int show_len = 0;
        while (show_len < (int)w->size && show_len < 40 && d[show_len] != '\n')
            show_len++;
        logf_("WRITE %llu fh %llu off %llu size %u write_flags %#x flags %#x (%s) %.*s", (unsigned long long)h->nodeid,
              (unsigned long long)w->fh, (unsigned long long)w->offset, w->size, w->write_flags, w->flags, whom(h), show_len, d);
        if (!nd || nd->data != mapw || w->offset + w->size > sizeof mapw)
            return reply(h->unique, -EACCES, NULL, 0), 0;
        memcpy(mapw + w->offset, d, w->size);
        if (w->offset + w->size > nd->size)
            nd->size = w->offset + w->size;
        struct write_out o = {w->size, 0};
        reply(h->unique, 0, &o, sizeof o);
        return 0;
    }
    case SETATTR: {
        // 書き戻しのキャッシュの段だけ。valid と、大きさを変えるならその大きさを出す (時刻はいまの時刻なので出さない)
        struct setattr_in *a = arg;
        if (!sh->wb || !nd) {
            logf_("%s %llu (not handled)", opname(h->opcode), (unsigned long long)h->nodeid);
            return reply(h->unique, -ENOSYS, NULL, 0), 0;
        }
        logf_("SETATTR %llu valid %#x fh %llu size %llu (%s)", (unsigned long long)h->nodeid, a->valid, (unsigned long long)a->fh,
              (unsigned long long)a->size, whom(h));
        if ((a->valid & (1 << 3)) && nd->data == mapw && a->size <= sizeof mapw) {
            if (a->size > nd->size)
                memset(mapw + nd->size, 0, a->size - nd->size);
            nd->size = a->size;
        }
        struct attr_out o = {0};
        o.attr_valid = nd->valid;
        fill_attr(&o.attr, nd);
        reply(h->unique, 0, &o, sizeof o);
        return 0;
    }
    case FSYNC: {
        struct fsync_in *f = arg;
        logf_("FSYNC %llu fh %llu fsync_flags %u (%s)", (unsigned long long)h->nodeid, (unsigned long long)f->fh, f->fsync_flags, whom(h));
        reply(h->unique, 0, NULL, 0);
        return 0;
    }
    case READDIR:
    case READDIRPLUS: {
        // READDIRPLUS は 1 つずつ entry_out (名前の LOOKUP の答え) を前につける。. は nodeid つき、.. は 0 (どちらも
        // カーネルは覚えないので数えない)
        struct read_in *r = arg;
        int plus = h->opcode == READDIRPLUS;
        logf_("%s %llu fh %llu off %llu size %u", opname(h->opcode), (unsigned long long)h->nodeid,
              (unsigned long long)r->fh, (unsigned long long)r->offset, r->size);
        char out[65536];
        size_t used = 0;
        // . と .. のあとに中のもの (位置は 1 から)
        static struct node dot, dotdot, extra[5];
        struct node *ents[16];
        const char *names[16];
        size_t lens[16];
        uint64_t inos[16];
        uint32_t types[16];
        int k = 0;
        dot = nd ? *nd : nodes[0];
        dotdot = (struct node){0};
        ents[k] = &dot, names[k] = ".", inos[k] = h->nodeid, types[k++] = DT_DIR;
        ents[k] = &dotdot, names[k] = "..", inos[k] = nd ? (nd->parent ? nd->parent : 1) : 1, types[k++] = DT_DIR;
        for (int i = 0; i < NNODES; i++)
            if (nodes[i].parent == h->nodeid && nodes[i].id != 1) {
                ents[k] = &nodes[i];
                names[k] = nodes[i].name;
                inos[k] = nodes[i].id + 100;
                types[k++] = (nodes[i].mode & S_IFMT) >> 12;
            }
        for (int i = 0; i < k; i++)
            lens[i] = strlen(names[i]);
        if (plus && sh->plus_bad && h->nodeid == 4) {
            // nodeid 0 (覚えない)、根 (1)、おかしな種類 (0)、名前の中の NUL、ふつうのもの
            extra[0] = (struct node){0, 4, "zero", 0100644, "", 0, 100, 0, 0};
            extra[1] = nodes[0];
            extra[2] = (struct node){13, 4, "badattr", 0, "", 0, 100, 0, 0};
            extra[3] = (struct node){14, 4, "nu\0l", 0100644, "", 0, 100, 0, 0};
            extra[4] = (struct node){15, 4, "late", 0100600, "late\n", 5, 100, 0, 0};
            const char *xn[] = {"zero", "rootid", "badattr", "nu\0l", "late"};
            size_t xl[] = {4, 6, 7, 4, 4};
            for (int i = 0; i < 5; i++) {
                ents[k] = &extra[i], names[k] = xn[i], lens[k] = xl[i];
                inos[k] = 200 + i, types[k++] = DT_REG;
            }
        }
        for (int i = (int)r->offset; i < k; i++) {
            size_t nl = lens[i];
            size_t hdr = plus ? sizeof(struct entry_out) : 0;
            size_t rec = (hdr + sizeof(struct dirent_hdr) + nl + 7) & ~7UL;
            if (used + rec > r->size || used + rec > sizeof out)
                break;
            memset(out + used, 0, rec);
            if (plus) {
                struct entry_out *e = (struct entry_out *)(out + used);
                e->nodeid = ents[i]->id;
                e->entry_valid = e->attr_valid = ents[i]->valid;
                fill_attr(&e->attr, ents[i]);
                if (i >= 2 && e->nodeid && e->nodeid < 16)
                    sh->looked[e->nodeid]++;
            }
            struct dirent_hdr *d = (struct dirent_hdr *)(out + used + hdr);
            d->ino = inos[i];
            d->off = i + 1;
            d->namelen = nl;
            d->type = types[i];
            memcpy(out + used + hdr + sizeof *d, names[i], nl);
            used += rec;
        }
        reply(h->unique, 0, out, used);
        return 0;
    }
    case RELEASE:
    case RELEASEDIR: {
        struct release_in *r = arg;
        logf_("%s %llu fh %llu flags %#x release_flags %#x", opname(h->opcode), (unsigned long long)h->nodeid,
              (unsigned long long)r->fh, r->flags, r->release_flags);
        reply(h->unique, 0, NULL, 0);
        return 0;
    }
    case FLUSH: {
        struct flush_in *f = arg;
        logf_("FLUSH %llu fh %llu (%s)", (unsigned long long)h->nodeid, (unsigned long long)f->fh, whom(h));
        reply(h->unique, nd && nd->id == 9 ? -EIO : 0, NULL, 0);
        return 0;
    }
    case READLINK:
        logf_("READLINK %llu", (unsigned long long)h->nodeid);
        if (!nd || (nd->mode & S_IFMT) != S_IFLNK)
            return reply(h->unique, -EINVAL, NULL, 0), 0;
        reply(h->unique, 0, nd->data, nd->size);
        return 0;
    case STATFS: {
        logf_("STATFS %llu", (unsigned long long)h->nodeid);
        struct kstatfs s = {0};
        s.blocks = 1000, s.bfree = 600, s.bavail = 500, s.files = 50, s.ffree = 40, s.bsize = 4096, s.namelen = 200,
        s.frsize = 1024;
        reply(h->unique, 0, &s, sizeof s);
        return 0;
    }
    case GETXATTR: {
        struct getxattr_in *g = arg;
        const char *name = (char *)arg + sizeof *g;
        logf_("GETXATTR %llu %s size %u", (unsigned long long)h->nodeid, name, g->size);
        const char *val = NULL;
        size_t len = 0;
        char tmp[64] = {0};
        if (h->nodeid == 2 && !strcmp(name, "user.k")) {
            val = "v1", len = 2;
        } else if (!strcmp(name, "system.posix_acl_access")) {
            acl_load();
            if (h->nodeid == 2 && acl_hello_len) {
                val = acl_hello, len = acl_hello_len;
            } else if (h->nodeid == 9) {
                const struct acl_ent e[] = {{ACL_UO, 6, 0}, {ACL_GO, 4, 0}, {ACL_O, 4, 0}};
                val = tmp, len = acl_make(tmp, 3, e, 3);
            } else if (h->nodeid == 8) {
                const struct acl_ent e[] = {{ACL_UO, 6, 0}};
                val = tmp, len = acl_make(tmp, 2, e, 1) + 2;
            }
        }
        if (!val)
            return reply(h->unique, -ENODATA, NULL, 0), 0;
        if (g->size == 0) {
            struct getxattr_out o = {len, 0};
            return reply(h->unique, 0, &o, sizeof o), 0;
        }
        if (g->size < len)
            return reply(h->unique, -ERANGE, NULL, 0), 0;
        reply(h->unique, 0, val, len);
        return 0;
    }
    case SETXATTR: {
        // system.* だけ (ほかは前のとおり ENOSYS)。hello の system.posix_acl_access は覚える。SETXATTR_EXT と答えたら頭は
        // 16 バイト (size、flags、setxattr_flags、pad)
        struct setxattr_in *x = arg;
        int ext = (init_flags & SETXATTR_EXT) != 0;
        const char *name = (char *)arg + (ext ? 16 : sizeof *x);
        const char *val = name + strlen(name) + 1;
        char ef[40] = "";
        if (ext)
            snprintf(ef, sizeof ef, " setxattr_flags %#x", ((uint32_t *)arg)[2]);
        if (strncmp(name, "system.", 7)) {
            logf_("%s %llu (not handled)", opname(h->opcode), (unsigned long long)h->nodeid);
            return reply(h->unique, -ENOSYS, NULL, 0), 0;
        }
        logf_("SETXATTR %llu %s size %u flags %#x%s: %s (%s)", (unsigned long long)h->nodeid, name, x->size, x->flags, ef,
              !strncmp(name, "system.posix_acl_", 17) ? acl_str(val, x->size) : "...", whom(h));
        if (h->nodeid == 2 && !strcmp(name, "system.posix_acl_access") && x->size <= sizeof acl_hello) {
            acl_loaded = 1;
            memcpy(acl_hello, val, x->size);
            acl_hello_len = x->size;
        }
        reply(h->unique, 0, NULL, 0);
        return 0;
    }
    case REMOVEXATTR: {
        const char *name = arg;
        logf_("REMOVEXATTR %llu %s (%s)", (unsigned long long)h->nodeid, name, whom(h));
        if (h->nodeid == 2 && !strcmp(name, "system.posix_acl_access")) {
            acl_loaded = 1;
            acl_hello_len = 0;
        }
        reply(h->unique, 0, NULL, 0);
        return 0;
    }
    case LISTXATTR: {
        struct getxattr_in *g = arg;
        logf_("LISTXATTR %llu size %u", (unsigned long long)h->nodeid, g->size);
        static const char names[] = "user.k\0user.long\0";
        if (g->size == 0) {
            struct getxattr_out o = {sizeof names - 1, 0};
            return reply(h->unique, 0, &o, sizeof o), 0;
        }
        reply(h->unique, 0, names, sizeof names - 1);
        return 0;
    }
    case ACCESS: {
        struct access_in *a = arg;
        logf_("ACCESS %llu mask %u", (unsigned long long)h->nodeid, a->mask);
        reply(h->unique, h->nodeid == 7 ? -EACCES : 0, NULL, 0);
        return 0;
    }
    case IOCTL: {
        struct ioctl_in *io = arg;
        logf_("IOCTL %llu fh %llu cmd %#x flags %#x in %u out %u", (unsigned long long)h->nodeid, (unsigned long long)io->fh,
              io->cmd, io->flags, io->in_size, io->out_size);
        char out[sizeof(struct ioctl_out) + 64] = {0};
        struct ioctl_out *o = (struct ioctl_out *)out;
        if (io->cmd == _IOR('F', 1, uint64_t)) {
            o->result = 0;
            memcpy(out + sizeof *o, "ioctl-ok", 8);
            reply(h->unique, 0, out, sizeof *o + 8);
        } else if (io->cmd == _IOW('F', 2, uint32_t)) {
            uint32_t v;
            memcpy(&v, (char *)arg + sizeof *io, 4);
            logf_("  ioctl in %u", v);
            o->result = 7;
            reply(h->unique, 0, out, sizeof *o);
        } else if (io->cmd == _IO('F', 3)) {
            o->result = 3;
            reply(h->unique, 0, out, sizeof *o);
        } else {
            reply(h->unique, -ENOTTY, NULL, 0);
        }
        return 0;
    }
    case FORGET:
    case BATCH_FORGET: {
        // 答えない。nodeid ごとに返った数を足す (FORGET は nodeid が header に、BATCH_FORGET は count と dummy のあとに
        // (nodeid, nlookup) が count こ)。送るのはカーネル (uid、gid、pid は 0) で、unique はつく
        if (h->opcode == FORGET && h->pid && h->len == sizeof *h + 8 && h->nodeid < 16) {
            // 覚えられなかった READDIRPLUS の 1 つ (Linux の fuse_force_forget): 読んだ人の要求として、すぐに来る
            logf_("FORGET %llu nlookup %llu (%s uid %u gid %u)", (unsigned long long)h->nodeid,
                  (unsigned long long)*(uint64_t *)arg, whom(h), h->uid, h->gid);
            sh->forgot[h->nodeid] += *(uint64_t *)arg;
            __sync_synchronize();
            return 0;
        }
        if (h->uid || h->gid || h->pid || !h->unique)
            sh->bad_forget++;
        if (h->opcode == FORGET) {
            if (h->len != sizeof *h + 8 || h->nodeid >= 16)
                sh->bad_forget++;
            else
                sh->forgot[h->nodeid] += *(uint64_t *)arg;
        } else {
            uint32_t count = *(uint32_t *)arg;
            uint64_t *one = (uint64_t *)((char *)arg + 8);
            if (h->len != sizeof *h + 8 + 16 * count || h->nodeid || !count)
                sh->bad_forget++;
            for (uint32_t i = 0; i < count && sizeof *h + 8 + 16 * (i + 1) <= (size_t)n; i++) {
                if (one[2 * i] < 16)
                    sh->forgot[one[2 * i]] += one[2 * i + 1];
                else
                    sh->bad_forget++;
            }
        }
        __sync_synchronize();
        return 0;
    }
    case POLL: {
        struct poll_in *p = arg;
        logf_("POLL %llu fh %llu kh %llu flags %#x events %#x", (unsigned long long)h->nodeid, (unsigned long long)p->fh,
              (unsigned long long)p->kh, p->flags, p->events);
        sh->kh = p->kh;
        sh->polls++;
        if (sh->poll_err)
            return reply(h->unique, sh->poll_err, NULL, 0), 0;
        struct poll_out r = {sh->poll_rev, 0};
        reply(h->unique, 0, &r, sizeof r);
        if (sh->poll_wake && (p->flags & 1)) {
            sh->poll_wake = 0;
            usleep(100000);
            sh->poll_rev = POLLIN;
            struct {
                struct out_header oh;
                uint64_t kh;
            } nt = {{sizeof nt, N_POLL, 0}, p->kh};
            ssize_t w = write(devfd, &nt, sizeof nt);
            logf_("notify poll wakeup kh %llu: %s", (unsigned long long)p->kh, err(w));
        }
        return 0;
    }
    case INTERRUPT:
        logf_("INTERRUPT");
        return 0;
    case DESTROY:
        logf_("DESTROY %llu (%s)", (unsigned long long)h->nodeid, whom(h));
        reply(h->unique, 0, NULL, 0);
        return 1;
    case BMAP: {
        // FIBMAP (fuseblk だけ): 答えは block + 1000
        struct {
            uint64_t block;
            uint32_t blocksize, padding;
        } *b = arg;
        logf_("BMAP %llu block %llu blocksize %u (%s)", (unsigned long long)h->nodeid, (unsigned long long)b->block, b->blocksize,
              whom(h));
        uint64_t o = b->block + 1000;
        reply(h->unique, -sh->bmap_err, sh->bmap_err ? NULL : &o, sh->bmap_err ? 0 : sizeof o);
        return 0;
    }
    case SYNCFS:
        logf_("SYNCFS %llu len %u (%s)%s", (unsigned long long)h->nodeid, h->len, whom(h), sh->syncfs_err ? ", answer error" : "");
        reply(h->unique, -sh->syncfs_err, NULL, 0);
        return 0;
    default:
        logf_("%s %llu (not handled)", opname(h->opcode), (unsigned long long)h->nodeid);
        reply(h->unique, -ENOSYS, NULL, 0);
        return 0;
    }
}

// INIT を受けて答える (答えの形のエラーをたしかめてから)
static int serve_init(char *buf, int checks) {
    ssize_t n = read(devfd, buf, 1 << 20);
    if (n < 0) {
        logf_("init read: %s", err(n));
        return -1;
    }
    struct in_header *h = (struct in_header *)buf;
    struct init_in *in = (struct init_in *)(buf + sizeof *h);
    // HAS_SYNCFS は /dev/fuse を CAP_SYS_ADMIN で開いたときだけ知らせる
    logf_("INIT len %u unique %s nodeid %llu (%s) %u.%u max_readahead %u%s%s", h->len, h->unique ? "set" : "0",
          (unsigned long long)h->nodeid, whom(h), in->major, in->minor, in->max_readahead,
          in->flags & SETXATTR_EXT ? " setxattr_ext" : "", in->flags & INIT_EXT && in->flags2 & HAS_SYNCFS2 ? " has_syncfs" : "");
    if (checks) {
        // 答えの形のまちがい
        struct out_header oh = {sizeof oh, 0, h->unique};
        logf_("  write 8 bytes: %s", err(write(devfd, &oh, 8)));
        oh.len = 100;
        logf_("  write len 100 but 16 bytes: %s", err(write(devfd, &oh, sizeof oh)));
        oh.len = sizeof oh;
        oh.unique = 0xdead00;
        logf_("  write unknown unique: %s", err(write(devfd, &oh, sizeof oh)));
        oh.unique = h->unique;
        oh.error = 5;
        logf_("  write error 5: %s", err(write(devfd, &oh, sizeof oh)));
        oh.error = -600;
        logf_("  write error -600: %s", err(write(devfd, &oh, sizeof oh)));
        oh.error = 0;
        oh.unique = 0;
        logf_("  write notify 0 before init: %s", err(write(devfd, &oh, sizeof oh)));
    }
    struct init_out o = {0};
    o.major = 7;
    o.minor = 47;
    o.max_readahead = in->max_readahead;
    o.flags = init_flags | (init_flags2 ? INIT_EXT : 0);
    o.flags2 = init_flags2;
    o.max_write = 65536;
    o.time_gran = 1;
    o.max_background = sh->init_bg;
    o.congestion_threshold = sh->init_cong;
    reply(h->unique, 0, &o, sizeof o);
    return 0;
}

static void server(int checks, int stop_after) {
    static char buf[1 << 20];
    if (serve_init(buf, checks) < 0)
        _exit(1);
    int served = 0;
    for (;;) {
        ssize_t n = read(devfd, buf, sizeof buf);
        if (n < 0) {
            if (errno == EINTR)
                continue;
            logf_("read: %s", err(n));
            _exit(0);
        }
        uint32_t op = ((struct in_header *)buf)->opcode;
        if (serve_one(buf, n))
            _exit(0);
        // FORGET は数えない (来るかはキャッシュしだい)
        if (stop_after && op != FORGET && op != BATCH_FORGET && ++served >= stop_after) {
            logf_("server stops");
            _exit(0);
        }
    }
}

// ---- 親 (つかう人) ----
static char mnt[300];
static int shown;

// サーバーが受けとった要求を出す (先に __barrier を引き、それまでに出た要求をみなサーバーに読ませる)
static void show(void) {
    char p[400];
    struct stat st;
    int b = sh->barriers;
    snprintf(p, sizeof p, "%s/__barrier", mnt);
    stat(p, &st);
    for (int i = 0; i < 100 && sh->barriers == b; i++)
        usleep(10000);
    __sync_synchronize();
    for (; shown < sh->n; shown++)
        printf("  srv: %s\n", sh->line[shown]);
}

// まだ見せていないサーバーの行に op ではじまるものが来るまで待つ (1 秒まで。後ろで送る RELEASE などが、umount で
// 切られる前にとどくように)
static void wait_srv(const char *op) {
    for (int i = 0; i < 100; i++) {
        __sync_synchronize();
        for (int k = shown; k < sh->n; k++)
            if (!strncmp(sh->line[k], op, strlen(op)))
                return;
        usleep(10000);
    }
}

// サーバーに返った数: nodeid=知らせた数/FORGET で返った数 (どちらか 0 でないもの)
static void forgets(const char *what) {
    __sync_synchronize();
    printf("%s:", what);
    for (int i = 1; i < 16; i++)
        if (sh->looked[i] || sh->forgot[i])
            printf(" %d=%ld/%ld", i, sh->looked[i], sh->forgot[i]);
    printf("%s\n", sh->bad_forget ? " (bad forget)" : "");
}

// /proc/sys/vm/drop_caches に書く
static int drop_caches(const char *v) {
    int f = open("/proc/sys/vm/drop_caches", O_WRONLY);
    if (f < 0)
        return -1;
    int r = write(f, v, strlen(v));
    int e = errno;
    close(f);
    errno = e;
    return r < 0 ? -1 : 0;
}

static const char *at(const char *name) {
    static char p[2][400];
    static int k;
    k ^= 1;
    snprintf(p[k], sizeof p[k], "%s%s%s", mnt, *name ? "/" : "", name);
    return p[k];
}

static void pstat(const char *what, const char *name) {
    struct stat st;
    int r = lstat(at(name), &st);
    if (r < 0) {
        printf("%s: %s\n", what, err(r));
        return;
    }
    printf("%s: mode %o nlink %lu uid %u size %lld blocks %lld blksize %ld ino %llu mtime %lld\n", what, st.st_mode,
           (unsigned long)st.st_nlink, st.st_uid, (long long)st.st_size, (long long)st.st_blocks, (long)st.st_blksize,
           (unsigned long long)st.st_ino, (long long)st.st_mtime);
}

// ACL の xattr を読む (size 0 なら大きさだけ)
static void acl_get(const char *what, const char *path, const char *name, size_t size) {
    char b[256];
    ssize_t n = getxattr(path, name, size ? b : NULL, size);
    printf("%s: %s%s%s\n", what, err(n), n > 0 && size ? " " : "", n > 0 && size ? acl_str(b, n) : "");
}

// ACL の xattr を書く (n が -1 なら len バイトのまま)
static void acl_set(const char *what, const char *path, const char *name, uint32_t ver, const struct acl_ent *e, int n, int flags) {
    char b[256];
    size_t len = acl_make(b, ver, e, n);
    printf("%s: %s\n", what, err(setxattr(path, name, b, len, flags)));
}

// mountinfo で LOOP と出すもと (loop の番号は Linux と aios でちがうことがある)
static char loop_path[64];

static void mountinfo_at(const char *mnt) {
    FILE *f = fopen("/proc/self/mountinfo", "r");
    char line[1024];
    while (f && fgets(line, sizeof line, f)) {
        char *lp = *loop_path ? strstr(line, loop_path) : NULL;
        if (lp) {
            size_t n = strlen(loop_path);
            memmove(lp + 4, lp + n, strlen(lp + n) + 1);
            memcpy(lp, "LOOP", 4);
        }
        char *sp = strchr(line, ' ');
        if (!sp)
            continue;
        // 5 つめの欄がマウント先
        char *q = line;
        for (int i = 0; i < 4 && q; i++)
            q = strchr(q + 1, ' ');
        if (!q || strncmp(q + 1, mnt, strlen(mnt)) || q[1 + strlen(mnt)] != ' ')
            continue;
        char *opts = strchr(q + 1 + strlen(mnt) + 1, ' ');
        char *dash = strstr(line, " - ");
        printf("mountinfo: mnt opts %.*s, %s", opts ? (int)(strcspn(q + 1 + strlen(mnt) + 1, " ")) : 0,
               q + 1 + strlen(mnt) + 1, dash ? dash + 3 : "?\n");
    }
    if (f)
        fclose(f);
}

static void mountinfo(void) {
    mountinfo_at(mnt);
}

static pid_t start(int fd, int checks, int stop_after) {
    pid_t pid = fork();
    if (pid == 0) {
        devfd = fd;
        server(checks, stop_after);
        _exit(0);
    }
    return pid;
}

static void wait_server(pid_t pid) {
    int st;
    for (int i = 0; i < 300; i++) {
        if (waitpid(pid, &st, WNOHANG) == pid) {
            printf("server exit %d\n", WIFEXITED(st) ? WEXITSTATUS(st) : -1);
            return;
        }
        usleep(10000);
    }
    kill(pid, SIGKILL);
    waitpid(pid, &st, 0);
    printf("server killed\n");
}

static void readall(const char *name, size_t chunk, int direct_show) {
    int fd = open(at(name), O_RDONLY);
    if (fd < 0) {
        printf("open %s: %s\n", name, err(fd));
        return;
    }
    char buf[30000];
    size_t total = 0;
    int reads = 0;
    for (;;) {
        ssize_t n = read(fd, buf + total, chunk);
        reads++;
        if (n <= 0) {
            if (n < 0)
                printf("read %s: %s\n", name, err(n));
            break;
        }
        total += n;
        if (total + chunk > sizeof buf)
            break;
    }
    unsigned sum = 0;
    for (size_t i = 0; i < total; i++)
        sum = sum * 31 + (unsigned char)buf[i];
    if (direct_show)
        printf("read %s: %zu bytes in %d reads: %.*s", name, total, reads, (int)total, buf);
    else
        printf("read %s: %zu bytes in %d reads, sum %08x\n", name, total, reads, sum);
    printf("close %s: %s\n", name, err(close(fd)));
}

// getdents64 を 1 回して出す
static long dents(int fd, const char *name, size_t bufsize) {
    char buf[65536];
    long n = syscall(SYS_getdents64, fd, buf, bufsize);
    printf("getdents %s (%zu): %s", name, bufsize, err(n));
    for (long o = 0; o < n;) {
        struct {
            uint64_t ino;
            int64_t off;
            unsigned short reclen;
            unsigned char type;
            char name[];
        } *d = (void *)(buf + o);
        printf(" [%s ino %llu off %lld type %u]", d->name, (unsigned long long)d->ino, (long long)d->off, d->type);
        o += d->reclen;
    }
    printf("\n");
    return n;
}

static void listdir(const char *name, size_t bufsize) {
    int fd = open(at(name), O_RDONLY | O_DIRECTORY);
    if (fd < 0) {
        printf("opendir %s: %s\n", name, err(fd));
        return;
    }
    while (dents(fd, name, bufsize) > 0)
        ;
    printf("close dir %s: %s\n", name, err(close(fd)));
}

// 知らせを書く (len は中身の大きさ)
static void notify(int nfd, const char *what, int code, const void *body, size_t len) {
    static char b[8192];
    struct out_header oh = {(uint32_t)(sizeof oh + len), code, 0};
    memcpy(b, &oh, sizeof oh);
    if (len)
        memcpy(b + sizeof oh, body, len);
    printf("notify %s: %s\n", what, err(write(nfd, b, sizeof oh + len)));
}

// poll / select / epoll_wait の答え
static void poll_show(const char *what, struct pollfd *p, int n, int ms) {
    int r = poll(p, n, ms);
    printf("%s: %s", what, err(r));
    for (int i = 0; i < n; i++)
        printf(" %#x", p[i].revents);
    printf("\n");
}

static void select_show(const char *what, int f, int r, int w, int x, int ms) {
    fd_set rs, ws, xs;
    FD_ZERO(&rs);
    FD_ZERO(&ws);
    FD_ZERO(&xs);
    if (r)
        FD_SET(f, &rs);
    if (w)
        FD_SET(f, &ws);
    if (x)
        FD_SET(f, &xs);
    struct timeval tv = {ms / 1000, ms % 1000 * 1000};
    int n = select(f + 1, &rs, &ws, &xs, &tv);
    printf("%s: %s r %d w %d x %d\n", what, err(n), FD_ISSET(f, &rs) != 0, FD_ISSET(f, &ws) != 0, FD_ISSET(f, &xs) != 0);
}

static void ewait_show(const char *what, int ep, int ms) {
    struct epoll_event e[4];
    int n = epoll_wait(ep, e, 4, ms);
    printf("%s: %s", what, err(n));
    for (int i = 0; i < n; i++)
        printf(" %#x/%llu", e[i].events, (unsigned long long)e[i].data.u64);
    printf("\n");
}

// /proc/sys の値 (終わりの改行なし)
static void sysctl_get(const char *name, char *v, size_t n) {
    char p[128];
    snprintf(p, sizeof p, "/proc/sys/%s", name);
    FILE *f = fopen(p, "r");
    v[0] = 0;
    if (f) {
        if (fgets(v, n, f))
            v[strcspn(v, "\n")] = 0;
        fclose(f);
    }
}

static void sysctl_set(const char *name, const char *v) {
    char p[128];
    snprintf(p, sizeof p, "/proc/sys/%s", name);
    int f = open(p, O_WRONLY);
    if (f < 0 || write(f, v, strlen(v)) < 0)
        printf("set %s: %s\n", name, err(-1));
    if (f >= 0)
        close(f);
}

// ---- fusectl ----
static char ctlmnt[320];
// つながり A と B のディレクトリの名前 (マウントのデバイスの番号。マシンごとにちがうので A と B と出す)
static unsigned ctl_a, ctl_b;

// マウントのデバイスの番号 (mountinfo の major:minor を、カーネルの dev_t (major << 20 | minor) に)
static unsigned ctl_dev(const char *mp) {
    FILE *m = fopen("/proc/self/mountinfo", "r");
    char line[1024], path[512];
    unsigned ma, mi, dev = 0;
    while (m && fgets(line, sizeof line, m))
        if (sscanf(line, "%*d %*d %u:%u %*s %511s", &ma, &mi, path) == 3 && !strcmp(path, mp))
            dev = ma << 20 | mi;
    if (m)
        fclose(m);
    return dev;
}

// テストの前からあるつながり (aios ではマシンの mcpfs など)。マシンごとにちがうので、ls から外し、. の nlink からも引く
static char ctl_pre[16][16];
static int ctl_npre;

static void ctl_note_pre(void) {
    DIR *d = opendir(ctlmnt);
    struct dirent *e;
    while (d && (e = readdir(d)))
        if (e->d_name[0] >= '0' && e->d_name[0] <= '9' && ctl_npre < 16)
            snprintf(ctl_pre[ctl_npre++], sizeof ctl_pre[0], "%s", e->d_name);
    if (d)
        closedir(d);
}

static int ctl_is_pre(const char *n) {
    for (int i = 0; i < ctl_npre; i++)
        if (!strcmp(ctl_pre[i], n))
            return 1;
    return 0;
}

static const char *ctl_alias(const char *n) {
    char x[16];
    snprintf(x, sizeof x, "%u", ctl_a);
    if (ctl_a && !strcmp(n, x))
        return "A";
    snprintf(x, sizeof x, "%u", ctl_b);
    if (ctl_b && !strcmp(n, x))
        return "B";
    return n[0] >= '0' && n[0] <= '9' ? "other" : n;
}

// "A/waiting" のような名前を fusectl の下のパスに
static const char *ctl_path(const char *rel) {
    static char p[400];
    if ((rel[0] == 'A' || rel[0] == 'B') && (rel[1] == 0 || rel[1] == '/'))
        snprintf(p, sizeof p, "%s/%u%s", ctlmnt, rel[0] == 'A' ? ctl_a : ctl_b, rel + 1);
    else
        snprintf(p, sizeof p, "%s/%s", ctlmnt, rel);
    return p;
}

static void ctl_list(const char *what, const char *rel) {
    DIR *d = opendir(ctl_path(rel));
    if (!d) {
        printf("%s: %s\n", what, err(-1));
        return;
    }
    printf("%s:", what);
    struct dirent *e;
    while ((e = readdir(d)))
        if (!ctl_is_pre(e->d_name))
            printf(" %s(%d)", ctl_alias(e->d_name), e->d_type);
    printf("\n");
    closedir(d);
}

static void ctl_stat(const char *rel) {
    struct stat s;
    int r = lstat(ctl_path(rel), &s);
    if (r == 0 && !strcmp(rel, "."))
        s.st_nlink -= ctl_npre;
    if (r < 0)
        printf("stat %s: %s\n", rel, err(r));
    else
        printf("stat %s: mode %o uid %u gid %u nlink %lu size %lld\n", rel, s.st_mode, s.st_uid, s.st_gid, (unsigned long)s.st_nlink,
               (long long)s.st_size);
}

static void put_esc(const char *s, size_t n) {
    for (size_t i = 0; i < n; i++) {
        if (s[i] == '\n')
            printf("\\n");
        else if (s[i] == 0)
            printf("\\0");
        else
            putchar(s[i]);
    }
}

static void ctl_read_fd(const char *what, int f) {
    char b[64];
    ssize_t n = read(f, b, sizeof b);
    printf("%s: ", what);
    if (n < 0) {
        printf("%s\n", err(n));
        return;
    }
    putchar('"');
    put_esc(b, n);
    printf("\"\n");
}

static void ctl_read(const char *rel) {
    int f = open(ctl_path(rel), O_RDONLY);
    char what[64];
    snprintf(what, sizeof what, "read %s", rel);
    if (f < 0) {
        printf("%s: open %s\n", what, err(f));
        return;
    }
    ctl_read_fd(what, f);
    close(f);
}

static void ctl_write_fd(const char *what, int f, const char *s, size_t len) {
    ssize_t n = write(f, s, len);
    printf("%s \"", what);
    put_esc(s, len);
    printf("\": %s\n", err(n));
}

static void ctl_write(const char *rel, const char *s, size_t len) {
    int f = open(ctl_path(rel), O_WRONLY);
    char what[64];
    snprintf(what, sizeof what, "write %s", rel);
    if (f < 0) {
        printf("%s: open %s\n", what, err(f));
        return;
    }
    ctl_write_fd(what, f, s, len);
    close(f);
}

int main(int argc, char **argv) {
    const char *base = argc > 1 ? argv[1] : "/tmp";
    snprintf(mnt, sizeof mnt, "%s/fuse-mnt", base);
    for (size_t i = 0; i < sizeof big; i++)
        big[i] = 'a' + i % 26;
    for (size_t i = 0; i < sizeof rabuf; i++)
        rabuf[i] = 'A' + i / 4096 % 26;
    sh = mmap(NULL, sizeof *sh, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    umount2(mnt, MNT_DETACH);
    rmdir(mnt);
    mkdir(mnt, 0755);
    setvbuf(stdout, NULL, _IONBF, 0);

    // ---- /dev/fuse ----
    struct stat dst;
    if (stat("/dev/fuse", &dst) == 0)
        // 許しの bit は見ない (Linux の devtmpfs は 0600 で udev が 0666 に。aios は udev がないので 0666)
        printf("/dev/fuse: %s rdev %u:%u\n", S_ISCHR(dst.st_mode) ? "chr" : "not chr", major(dst.st_rdev), minor(dst.st_rdev));
    else
        printf("/dev/fuse: %s\n", err(-1));
    int fd = open("/dev/fuse", O_RDWR);
    if (fd < 0) {
        printf("open /dev/fuse: %s\n", err(fd));
        return 1;
    }
    char small[16];
    printf("read before mount: %s\n", err(read(fd, small, sizeof small)));
    printf("write before mount: %s\n", err(write(fd, small, sizeof small)));
    int ofl = fcntl(fd, F_GETFL);
    printf("fcntl getfl: %#x\n", ofl);

    // ---- mount のオプション ----
    char opts[256];
    int regular = open("/proc/self/stat", O_RDONLY);
    struct {
        const char *what;
        const char *fmt;
        int fdv;
    } bad[] = {
        {"no fd", "rootmode=40000,user_id=0,group_id=0", -1},
        {"no rootmode", "fd=%d,user_id=0,group_id=0", fd},
        {"no user_id", "fd=%d,rootmode=40000,group_id=0", fd},
        {"no group_id", "fd=%d,rootmode=40000,user_id=0", fd},
        {"fd not fuse", "fd=%d,rootmode=40000,user_id=0,group_id=0", regular},
        {"fd closed", "fd=%d,rootmode=40000,user_id=0,group_id=0", 999},
        {"bad rootmode", "fd=%d,rootmode=170000,user_id=0,group_id=0", fd},
        {"unknown option", "fd=%d,rootmode=40000,user_id=0,group_id=0,colour=red", fd},
        {"blksize", "fd=%d,rootmode=40000,user_id=0,group_id=0,blksize=4096", fd},
    };
    for (size_t i = 0; i < sizeof bad / sizeof bad[0]; i++) {
        snprintf(opts, sizeof opts, bad[i].fmt, bad[i].fdv);
        printf("mount %s: %s\n", bad[i].what, err(mount("fusetest", mnt, "fuse", 0, opts)));
    }
    close(regular);

    // ---- マウント ----
    snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0,max_read=16384", fd);
    printf("mount: %s\n", err(mount("fusetest", mnt, "fuse", MS_NOSUID | MS_NODEV, opts)));
    printf("read small buffer: %s\n", err(read(fd, small, sizeof small)));
    char mid[8191];
    printf("read 8191 buffer: %s\n", err(read(fd, mid, sizeof mid)));
    snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
    char mnt2[320];
    snprintf(mnt2, sizeof mnt2, "%s/fuse-mnt2", base);
    mkdir(mnt2, 0755);
    pid_t srv = start(fd, 1, 0);
    close(fd);
    mountinfo();
    show();

    printf("== root\n");
    pstat("stat root", "");
    pstat("stat root again", "");
    show();

    printf("== lookup\n");
    pstat("stat hello", "hello");
    pstat("stat hello again", "hello");
    pstat("stat big", "big");
    pstat("stat missing", "missing");
    pstat("stat missing again", "missing");
    pstat("stat neg", "neg");
    pstat("stat neg again", "neg");
    pstat("stat short", "short");
    pstat("stat vol", "vol");
    pstat("stat vol again", "vol");
    pstat("stat dir/a", "dir/a");
    pstat("stat hello/x", "hello/x");
    show();

    printf("== read\n");
    readall("hello", 100, 1);
    show();
    readall("hello", 100, 1);
    show();
    readall("big", 7000, 0);
    show();
    readall("keep", 100, 1);
    readall("keep", 100, 1);
    show();
    {
        int a = open(at("hello"), O_RDONLY);
        int b = dup(a);
        printf("close dup: %s\n", err(close(b)));
        show();
        char c[4];
        printf("pread 7: %s\n", err(pread(a, c, 4, 7)));
        printf("close: %s\n", err(close(a)));
        show();
    }
    {
        int k = open(at("keep"), O_RDONLY);
        printf("close keep (flush EIO): %s\n", err(close(k)));
        show();
    }
    printf("open eio: %s\n", err(open(at("eio"), O_RDONLY)));
    {
        int w = open(at("hello"), O_WRONLY);
        printf("open hello wronly: %s", w >= 0 ? "ok" : err(w));
        printf(" close %s\n", err(close(w)));
        int a = open(at("dir/a"), O_RDONLY);
        printf("open dir/a: %s", a >= 0 ? "ok" : err(a));
        printf(" close %s\n", err(close(a)));
    }
    show();

    printf("== readdir\n");
    listdir("", 4096);
    show();
    listdir("dir", 200);
    show();

    printf("== readlink\n");
    {
        char l[64];
        ssize_t n = readlink(at("link"), l, sizeof l);
        printf("readlink: %s %.*s\n", err(n), n > 0 ? (int)n : 0, l);
        n = readlink(at("link"), l, sizeof l);
        printf("readlink again: %s %.*s\n", err(n), n > 0 ? (int)n : 0, l);
        pstat("stat through link", "link");
        struct stat st;
        printf("stat follow link: %s\n", err(stat(at("link"), &st)));
    }
    show();

    printf("== xattr\n");
    {
        char v[64];
        ssize_t n = getxattr(at("hello"), "user.k", NULL, 0);
        printf("getxattr size: %s\n", err(n));
        n = getxattr(at("hello"), "user.k", v, sizeof v);
        printf("getxattr: %s %.*s\n", err(n), n > 0 ? (int)n : 0, v);
        n = getxattr(at("hello"), "user.k", v, 1);
        printf("getxattr small: %s\n", err(n));
        n = getxattr(at("hello"), "user.none", v, sizeof v);
        printf("getxattr none: %s\n", err(n));
        n = listxattr(at("hello"), v, sizeof v);
        printf("listxattr: %s", err(n));
        for (ssize_t i = 0; i < n; i += strlen(v + i) + 1)
            printf(" %s", v + i);
        printf("\n");
        n = listxattr(at("hello"), NULL, 0);
        printf("listxattr size: %s\n", err(n));
        n = setxattr(at("hello"), "user.k", "x", 1, 0);
        printf("setxattr: %s\n", err(n));
    }
    show();

    printf("== ioctl\n");
    {
        int f = open(at("hello"), O_RDONLY);
        char out[8] = {0};
        printf("ioctl IOR: %s %.8s\n", err(ioctl(f, _IOR('F', 1, uint64_t), out)), out);
        uint32_t v = 42;
        printf("ioctl IOW: %s\n", err(ioctl(f, _IOW('F', 2, uint32_t), &v)));
        printf("ioctl IO: %s\n", err(ioctl(f, _IO('F', 3))));
        printf("ioctl unknown: %s\n", err(ioctl(f, _IO('F', 9))));
        v = 0;
        printf("ioctl FIONREAD: %s %u\n", err(ioctl(f, FIONREAD, &v)), v);
        close(f);
    }
    show();

    printf("== statfs and access\n");
    {
        struct statfs s;
        int r = statfs(mnt, &s);
        printf("statfs: %s type %#lx bsize %ld blocks %llu bfree %llu bavail %llu files %llu ffree %llu namelen %ld frsize %ld\n",
               err(r), (long)s.f_type, (long)s.f_bsize, (unsigned long long)s.f_blocks, (unsigned long long)s.f_bfree,
               (unsigned long long)s.f_bavail, (unsigned long long)s.f_files, (unsigned long long)s.f_ffree, (long)s.f_namelen,
               (long)s.f_frsize);
        printf("access hello R_OK: %s\n", err(access(at("hello"), R_OK)));
        printf("access hello F_OK: %s\n", err(access(at("hello"), F_OK)));
        printf("access eio X_OK: %s\n", err(access(at("eio"), X_OK)));
        printf("chdir dir: %s\n", err(chdir(at("dir"))));
        printf("chdir back: %s\n", err(chdir("/")));
    }
    show();

    printf("== writes\n");
    printf("mkdir: %s\n", err(mkdir(at("newdir"), 0755)));
    printf("unlink hello: %s\n", err(unlink(at("hello"))));
    printf("chmod hello: %s\n", err(chmod(at("hello"), 0600)));
    show();

    printf("== mmap\n");
    {
        // MAP_PRIVATE で読む (ページキャッシュに READ)。fd を閉じても読める
        int a = open(at("hello"), O_RDONLY);
        char *p = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, a, 0);
        printf("mmap hello private: %s\n", p == MAP_FAILED ? err(-1) : "ok");
        close(a);
        if (p != MAP_FAILED) {
            printf("  read %.11s, past the end %d\n", p, p[100]);
            munmap(p, 4096);
        }
        show();
        // FOPEN_DIRECT_IO のもの: MAP_PRIVATE は写せ (ページキャッシュで)、MAP_SHARED は ENODEV (DIRECT_IO_ALLOW_MMAP なし)
        int b = open(at("big"), O_RDONLY);
        p = mmap(NULL, 8192, PROT_READ, MAP_PRIVATE, b, 4096);
        printf("mmap big private: %s\n", p == MAP_FAILED ? err(-1) : "ok");
        if (p != MAP_FAILED) {
            printf("  read %.4s %.4s\n", p, p + 4096);
            munmap(p, 8192);
        }
        void *q = mmap(NULL, 4096, PROT_READ, MAP_SHARED, b, 0);
        printf("mmap big shared: %s\n", q == MAP_FAILED ? err(-1) : "ok");
        if (q != MAP_FAILED)
            munmap(q, 4096);
        close(b);
        show();
        // MAP_SHARED で書く: msync で書き出す (WRITE_CACHE の WRITE、ファイルの終わりまで。それから FSYNC)。fd を閉じると
        // FLUSH。写しを外すと書き出してから RELEASE
        int c = open(at("mapw"), O_RDWR);
        p = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, c, 0);
        printf("mmap mapw shared: %s\n", p == MAP_FAILED ? err(-1) : "ok");
        if (p != MAP_FAILED) {
            printf("  read %.11s\n", p);
            memcpy(p, "MAPPED", 6);
            p[40] = 'x';
            show();
            // read と写しは同じページ: 書き出す前でも read に見え、write は写しに見える
            char rb[16] = "";
            printf("pread while dirty: %s %.11s\n", err(pread(c, rb, 11, 0)), rb);
            show();
            printf("msync: %s\n", err(msync(p, 4096, MS_SYNC)));
            show();
            printf("msync clean: %s\n", err(msync(p, 4096, MS_SYNC)));
            show();
            printf("pwrite: %s\n", err(pwrite(c, "w", 1, 1)));
            printf("  mapping now %.11s\n", p);
            show();
            // fsync と fdatasync: 書いたページを書き出してから FSYNC (fsync_flags 0 と 1)
            p[2] = 'p';
            printf("fsync: %s\n", err(fsync(c)));
            show();
            printf("fdatasync: %s\n", err(fdatasync(c)));
            show();
            // sync(2) と syncfs も書き出す (FSYNC は送らない。SYNCFS は virtiofs だけ)
            p[4] = 's';
            sync();
            printf("sync: done\n");
            show();
            p[5] = 'S';
            printf("syncfs: %s\n", err(syncfs(c)));
            show();
            printf("syncfs clean: %s\n", err(syncfs(c)));
            show();
            // ときどきの書き出し: dirty_writeback_centisecs ごとに、書きはじめてから dirty_expire_centisecs をすぎたもの
            // (書く前に変える: dirty_writeback_centisecs を変えると、書いたものをみなすぐに書く)
            char oe[32], ow[32];
            sysctl_get("vm/dirty_expire_centisecs", oe, sizeof oe);
            sysctl_get("vm/dirty_writeback_centisecs", ow, sizeof ow);
            printf("dirty_expire_centisecs %s, dirty_writeback_centisecs %s\n", oe, ow);
            sysctl_set("vm/dirty_expire_centisecs", "100");
            sysctl_set("vm/dirty_writeback_centisecs", "50");
            // (変えたときの、みなを書くのが終わるのを待ってから書く)
            usleep(200000);
            int before = sh->n;
            p[4] = 'e';
            usleep(300000);
            printf("written in 0.3 s: %s\n", sh->n != before ? "yes" : "no");
            for (int i = 0; i < 100 && sh->n == before; i++)
                usleep(50000);
            printf("written in 5 s: %s\n", sh->n != before ? "yes" : "no");
            show();
            sysctl_set("vm/dirty_writeback_centisecs", ow);
            sysctl_set("vm/dirty_expire_centisecs", oe);
            // 書いたまま閉じる: FLUSH の前に書き出す
            p[3] = 'Q';
            printf("close fd: %s\n", err(close(c)));
            show();
            p[6] = '!';
            printf("munmap: %s\n", err(munmap(p, 4096)));
            show();
        } else
            close(c);
        readall("mapw", 100, 1);
        show();
        int r = open(at("mapw"), O_RDONLY);
        printf("mmap shared write on rdonly: %s\n", mmap(NULL, 4096, PROT_WRITE, MAP_SHARED, r, 0) == MAP_FAILED ? err(-1) : "ok");
        close(r);
        show();
    }

    printf("== mmap, pages together\n");
    {
        // 書き出しは、続いたページを 1 つの WRITE にまとめる (Linux の fuse_writepages: max_pages と max_write まで)
        int c = open(at("mapw"), O_RDWR);
        printf("pwrite at 16383: %s\n", err(pwrite(c, "z", 1, 16383)));
        char *p = mmap(NULL, 16384, PROT_READ | PROT_WRITE, MAP_SHARED, c, 0);
        printf("mmap 4 pages: %s\n", p == MAP_FAILED ? err(-1) : "ok");
        show();
        if (p != MAP_FAILED) {
            p[0] = 'A';
            p[4096] = 'B';
            p[3 * 4096] = 'D';
            show();
            printf("msync: %s\n", err(msync(p, 16384, MS_SYNC)));
            show();
            p[4096 + 1] = 'b';
            p[2 * 4096] = 'C';
            p[3 * 4096 + 1] = 'd';
            printf("munmap: %s\n", err(munmap(p, 16384)));
        }
        close(c);
        show();
    }

    printf("== write, then read from the cache\n");
    {
        // 書いたものはページのキャッシュにも (Linux の fuse_perform_write): ページをみな書けば読めるまま、キャッシュに
        // なかったページの一部だけなら書きかけ (読むときはそのページだけ READ)
        int c = open(at("mapw"), O_RDWR);
        static char q[4096];
        memset(q, 'q', sizeof q);
        printf("pwrite page 1: %s\n", err(pwrite(c, q, 4096, 4096)));
        printf("pwrite in page 2: %s\n", err(pwrite(c, "r", 1, 8192 + 10)));
        show();
        char b[8] = "";
        printf("pread page 1: %s %.4s\n", err(pread(c, b, 4, 4096)), b);
        show();
        printf("pread page 2: %s %.1s\n", err(pread(c, b, 1, 8192 + 10)), b);
        show();
        printf("pread page 3: %s %.1s\n", err(pread(c, b, 1, 12288)), b);
        show();
        printf("pread page 0: %s %.4s\n", err(pread(c, b, 4, 0)), b);
        show();
        close(c);
        show();
    }

    printf("== readahead\n");
    {
        // 先読み (Linux の ondemand readahead: mm/readahead.c)。開くたびにキャッシュを捨てる (FOPEN_KEEP_CACHE でない)。
        // まどの覚えは開いた口ごと
        static char b[65536];
        int r = open(at("ra"), O_RDONLY);
        // 1 ページずつ順に: 4 ページのまどからはじめ、印のページで次のまど
        char got[64] = "";
        for (int i = 0; i < 48; i++)
            got[i] = read(r, b, 4096) == 4096 ? b[0] : '?';
        printf("read 48 pages one by one: %s\n", got);
        show();
        close(r);
        r = open(at("ra"), O_RDONLY);
        for (int i = 0; i < 3; i++)
            got[i] = read(r, b, 65536) == 65536 ? b[0] : '?';
        got[3] = 0;
        printf("read 64 KiB 3 times: %s\n", got);
        show();
        close(r);
        // ばらばら (まどを変えない) から、続けて読むと先読み
        r = open(at("ra"), O_RDONLY);
        int pgs[] = {50, 20, 21, 22, 23, 24, 26};
        for (int i = 0; i < 7; i++)
            got[i] = pread(r, b, 4096, pgs[i] * 4096L) == 4096 ? b[0] : '?';
        got[7] = 0;
        printf("pread pages 50 20 21 22 23 24 26: %s\n", got);
        show();
        close(r);
        // まどの中のキャッシュにあるページはとばして続ける
        r = open(at("ra"), O_RDONLY);
        int pgs2[] = {2, 0, 1};
        for (int i = 0; i < 3; i++)
            got[i] = pread(r, b, 4096, pgs2[i] * 4096L) == 4096 ? b[0] : '?';
        got[3] = 0;
        printf("pread pages 2 0 1: %s\n", got);
        show();
        printf("pread page 10: %c\n", pread(r, b, 4096, 10 * 4096L) == 4096 ? b[0] : '?');
        show();
        printf("pread 8 pages from 8: %zd\n", pread(r, b, 32768, 8 * 4096L));
        show();
        close(r);
        // 2 つの口が同じキャッシュを読む (印は片方のまどのもの)
        r = open(at("ra"), O_RDONLY);
        int r2 = open(at("ra"), O_RDONLY);
        printf("a page 0: %c\n", pread(r, b, 4096, 0) == 4096 ? b[0] : '?');
        show();
        printf("b page 1: %c\n", pread(r2, b, 4096, 4096) == 4096 ? b[0] : '?');
        show();
        printf("a page 4: %c\n", pread(r, b, 4096, 4 * 4096L) == 4096 ? b[0] : '?');
        show();
        close(r2);
        close(r);
        // ファイルの終わりのそば
        r = open(at("ra"), O_RDONLY);
        printf("pread page 98: %zd\n", pread(r, b, 4096, 98 * 4096L));
        printf("pread page 99: %zd\n", pread(r, b, 4096, 99 * 4096L));
        printf("pread page 100: %zd\n", pread(r, b, 4096, 100 * 4096L));
        printf("pread past the end: %zd\n", pread(r, b, 4096, 101 * 4096L));
        show();
        close(r);
        // 写したところ: フォルトは read-around (ra_pages のまどをまん中に、1/4 を先読みの印から)
        r = open(at("ra"), O_RDONLY);
        char *m = mmap(NULL, sizeof rabuf, PROT_READ, MAP_PRIVATE, r, 0);
        if (m != MAP_FAILED) {
            printf("mmap page 50: %c\n", m[50 * 4096]);
            show();
            printf("mmap page 58: %c\n", m[58 * 4096]);
            show();
            printf("mmap page 0: %c\n", m[0]);
            show();
            printf("mmap page 70: %c, 66: %c\n", m[70 * 4096], m[66 * 4096]);
            show();
            munmap(m, sizeof rabuf);
        } else
            printf("mmap ra: %s\n", err(-1));
        close(r);
        show();
    }

    printf("== fadvise and madvise\n");
    {
        // 先読みの知らせ (Linux の generic_fadvise: FUSE は fadvise を持たない)
        static char b[16384];
        int r = open(at("ra"), O_RDONLY);
        // RANDOM: 頼んだ分だけ読む (FMODE_RANDOM)
        printf("fadvise RANDOM: %d\n", posix_fadvise(r, 0, 0, POSIX_FADV_RANDOM));
        for (int i = 0; i < 4; i++)
            pread(r, b, 4096, i * 4096L);
        printf("pread pages 0-3\n");
        show();
        printf("pread 3 pages from 8: %zd\n", pread(r, b, 12288, 8 * 4096L));
        show();
        // SEQUENTIAL: まどが 2 倍
        printf("fadvise SEQUENTIAL: %d\n", posix_fadvise(r, 0, 0, POSIX_FADV_SEQUENTIAL));
        for (int i = 20; i < 40; i++)
            pread(r, b, 4096, i * 4096L);
        printf("pread pages 20-39\n");
        show();
        printf("fadvise NORMAL: %d\n", posix_fadvise(r, 0, 0, POSIX_FADV_NORMAL));
        // WILLNEED: そこを先読み (ra_pages か io_pages まで)
        printf("fadvise WILLNEED 60-67: %d\n", posix_fadvise(r, 60 * 4096L, 8 * 4096L, POSIX_FADV_WILLNEED));
        show();
        printf("fadvise WILLNEED 90-: %d\n", posix_fadvise(r, 90 * 4096L, 0, POSIX_FADV_WILLNEED));
        show();
        printf("readahead 70-71: %ld\n", (long)syscall(SYS_readahead, r, 70 * 4096L, 8192L));
        show();
        // DONTNEED: キャッシュを捨てる
        printf("fadvise DONTNEED 60-63: %d\n", posix_fadvise(r, 60 * 4096L, 4 * 4096L, POSIX_FADV_DONTNEED));
        printf("pread page 61: %zd\n", pread(r, b, 4096, 61 * 4096L));
        printf("pread page 64: %zd\n", pread(r, b, 4096, 64 * 4096L));
        show();
        close(r);
        show();
        // madvise: RANDOM はフォルトのページだけ、SEQUENTIAL は先読み、WILLNEED はそこを先読み
        r = open(at("ra"), O_RDONLY);
        char *m = mmap(NULL, sizeof rabuf, PROT_READ, MAP_PRIVATE, r, 0);
        if (m != MAP_FAILED) {
            printf("madvise RANDOM: %d\n", madvise(m, sizeof rabuf, MADV_RANDOM));
            printf("mmap page 50: %c\n", m[50 * 4096]);
            show();
            printf("madvise SEQUENTIAL: %d\n", madvise(m, sizeof rabuf, MADV_SEQUENTIAL));
            printf("mmap page 10: %c\n", m[10 * 4096]);
            show();
            printf("mmap page 11: %c, 12: %c\n", m[11 * 4096], m[12 * 4096]);
            show();
            printf("madvise NORMAL: %d\n", madvise(m, sizeof rabuf, MADV_NORMAL));
            printf("madvise WILLNEED 80-87: %d\n", madvise(m + 80 * 4096, 8 * 4096, MADV_WILLNEED));
            show();
            munmap(m, sizeof rabuf);
        } else
            printf("mmap ra: %s\n", err(-1));
        close(r);
        show();
        // 実行の写し (VM_EXEC): 64 KiB にそろえたまど (exec_folio_order) を写しの中で、印なし
        r = open(at("ra"), O_RDONLY);
        m = mmap(NULL, 20 * 4096, PROT_READ | PROT_EXEC, MAP_PRIVATE, r, 40 * 4096);
        if (m != MAP_FAILED) {
            printf("exec mmap of pages 40-59, page 45: %c\n", m[5 * 4096]);
            show();
            munmap(m, 20 * 4096);
        } else
            printf("exec mmap ra: %s\n", err(-1));
        m = mmap(NULL, 40 * 4096, PROT_READ | PROT_EXEC, MAP_PRIVATE, r, 0);
        if (m != MAP_FAILED) {
            printf("exec mmap of pages 0-39, page 3: %c\n", m[3 * 4096]);
            printf("page 36: %c\n", m[36 * 4096]);
            show();
            munmap(m, 40 * 4096);
        } else
            printf("exec mmap ra: %s\n", err(-1));
        close(r);
        show();
    }

    printf("== other user\n");
    {
        pid_t c = fork();
        if (c == 0) {
            if (setgid(65534) || setuid(65534))
                _exit(9);
            struct stat st;
            printf("other stat root: %s\n", err(stat(mnt, &st)));
            printf("other stat hello: %s\n", err(stat(at("hello"), &st)));
            printf("other open hello: %s\n", err(open(at("hello"), O_RDONLY)));
            struct statfs s;
            int r = statfs(mnt, &s);
            printf("other statfs: %s type %#lx blocks %llu\n", err(r), (long)s.f_type, (unsigned long long)s.f_blocks);
            _exit(0);
        }
        int st;
        waitpid(c, &st, 0);
    }
    show();

    printf("== second mount of the same connection\n");
    {
        // 同じ /dev/fuse の口でもう 1 つ (Linux 7.4 は同じつながりを 2 つめのところにもマウントする)
        int f2 = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", f2);
        // 読むだけのマウントは、ファイルシステム (super block) も読むだけ (mountinfo の 2 つめの ro)
        printf("mount fresh fd elsewhere read-only: %s\n", err(mount("fusetest2", mnt2, "fuse.second", MS_RDONLY, opts)));
        mountinfo_at(mnt2);
        printf("umount: %s\n", err(umount2(mnt2, MNT_DETACH)));
        close(f2);
    }

    printf("== forget\n");
    {
        // 名前を知らせた数 (LOOKUP の答え) は、inode を捨てるときに FORGET (たまっていれば BATCH_FORGET) で返る。期限の
        // 切れた名前 (vol) も覚えたまま (見なおすと数が増える)。drop_caches の 2 で、使われていないものを捨てる (開いている
        // keep (9) は閉じてから)。根は返らない。2 回ずつ書く (Linux の dcache は子を捨ててから親を捨てる)
        show();
        forgets("before");
        struct stat st;
        int r = stat("/proc/sys/vm/drop_caches", &st);
        printf("drop_caches: %s mode %o\n", err(r), r == 0 ? st.st_mode : 0);
        printf("open drop_caches for reading: %s\n", err(open("/proc/sys/vm/drop_caches", O_RDONLY)));
        printf("drop_caches 0: %s\n", err(drop_caches("0")));
        printf("drop_caches 5: %s\n", err(drop_caches("5")));
        int k = open(at("keep"), O_RDONLY);
        printf("drop_caches 2: %s\n", err(drop_caches("2")));
        printf("drop_caches 2 again: %s\n", err(drop_caches("2")));
        show();
        forgets("dropped");
        close(k);
        drop_caches("2");
        drop_caches("2");
        show();
        forgets("closed keep");
        pstat("stat hello after", "hello");
        pstat("stat dir/a after", "dir/a");
        show();
        forgets("looked again");
    }

    printf("== create\n");
    {
        // O_CREAT は (名前を覚えていなければ LOOKUP のあと) CREATE 1 つで作って開く。O_EXCL であるものは要求なしに
        // EEXIST (O_EXCL なら O_TRUNC は送らない)。サーバーの EEXIST は覚えた「ない」を捨てる。CREATE が ENOSYS なら、
        // それからは MKNOD と OPEN (O_TRUNC は送らず、作ったばかりなので切りつめもしない)
        umask(022);
        int f = open(at("new"), O_CREAT | O_WRONLY, 0666);
        printf("create new: %s\n", f >= 0 ? "ok" : err(f));
        pstat("stat new", "new");
        printf("close new: %s\n", err(close(f)));
        show();
        printf("create new again, excl: %s\n", err(open(at("new"), O_CREAT | O_EXCL | O_WRONLY, 0666)));
        printf("create neg, excl, server says EEXIST: %s\n", err(open(at("neg"), O_CREAT | O_EXCL | O_TRUNC | O_WRONLY, 0600)));
        pstat("stat neg after", "neg");
        show();
        sh->no_create = 1;
        __sync_synchronize();
        f = open(at("new2"), O_CREAT | O_RDWR | O_TRUNC, 0640);
        printf("create new2, CREATE is ENOSYS: %s\n", f >= 0 ? "ok" : err(f));
        close(f);
        f = open(at("new3"), O_CREAT | O_RDWR, 0600);
        printf("create new3: %s\n", f >= 0 ? "ok" : err(f));
        close(f);
        pstat("stat new3", "new3");
        show();
        forgets("created");
    }

    printf("== umount\n");
    printf("umount: %s\n", err(umount2(mnt, 0)));
    wait_server(srv);
    __sync_synchronize();
    for (; shown < sh->n; shown++)
        printf("  srv: %s\n", sh->line[shown]);
    // umount では返らない
    forgets("after umount");

    printf("== default_permissions, owned by another user\n");
    {
        // fusermount3 で root でない人 (65534) がマウントしたときと同じ形。根ははじめ rootmode (0500) だけで持ち主は 0
        // なので、根を stat する前に通るときは属性を聞きなおしてから見る (Linux の fuse_permission)。root は allow_other
        // がないので入れない (show の __barrier も使えないので、外してサーバーが終わってから要求を出す)
        attr_uid = 65534;
        fd = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40500,user_id=65534,group_id=65534,default_permissions", fd);
        printf("mount: %s\n", err(mount("fusetest", mnt, "fuse", MS_NOSUID | MS_NODEV, opts)));
        srv = start(fd, 0, 0);
        close(fd);
        pid_t c = fork();
        if (c == 0) {
            if (setgid(65534) || setuid(65534))
                _exit(9);
            int f = open(at("hello"), O_RDONLY);
            printf("user open hello before any stat: %s\n", f >= 0 ? "ok" : err(f));
            if (f >= 0)
                close(f);
            f = open(at("dir/a"), O_RDONLY);
            printf("user open dir/a: %s\n", f >= 0 ? "ok" : err(f));
            if (f >= 0)
                close(f);
            struct stat st;
            printf("user stat root: %s mode %o uid %u\n", err(stat(mnt, &st)), st.st_mode, st.st_uid);
            _exit(0);
        }
        int st;
        waitpid(c, &st, 0);
        struct stat rs;
        printf("root stat root: %s\n", err(stat(mnt, &rs)));
        printf("umount: %s\n", err(umount2(mnt, 0)));
        wait_server(srv);
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
        attr_uid = 0;
    }

    printf("== server goes away\n");
    fd = open("/dev/fuse", O_RDWR);
    snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
    printf("mount: %s\n", err(mount("fusetest", mnt, "fuse", 0, opts)));
    srv = start(fd, 0, 1);
    close(fd);
    pstat("stat hello", "hello");
    wait_server(srv);
    pstat("stat hello after", "hello");
    pstat("stat root after", "");
    printf("open after: %s\n", err(open(at("big"), O_RDONLY)));
    {
        struct statfs s;
        printf("statfs after: %s\n", err(statfs(mnt, &s)));
    }
    printf("umount: %s\n", err(umount2(mnt, 0)));
    __sync_synchronize();
    for (; shown < sh->n; shown++)
        printf("  srv: %s\n", sh->line[shown]);

    printf("== readdirplus\n");
    {
        // DO_READDIRPLUS: READDIR のかわりにいつも READDIRPLUS。答えの名前と属性を覚え (知らせた数を足す)、LOOKUP なしで
        // stat できる。読む人の入れ物に入らなかったものも覚える。. と .. と nodeid 0 は覚えない。根の nodeid、おかしな
        // 属性、名前の中の NUL は覚えず、その nodeid にすぐ FORGET 1 (読んだ人の要求として)
        for (int i = 0; i < 16; i++)
            sh->looked[i] = sh->forgot[i] = 0;
        init_flags = DO_READDIRPLUS;
        fd = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
        printf("mount: %s\n", err(mount("fusetest", mnt, "fuse", 0, opts)));
        srv = start(fd, 0, 0);
        close(fd);
        show();
        listdir("", 120);
        show();
        pstat("stat hello", "hello");
        pstat("stat vol", "vol");
        pstat("stat dir/a", "dir/a");
        show();
        forgets("listed");
        sh->plus_bad = 1;
        __sync_synchronize();
        listdir("dir", 65536);
        show();
        pstat("stat dir/late", "dir/late");
        pstat("stat dir/zero", "dir/zero");
        show();
        forgets("bad entries");
        printf("umount: %s\n", err(umount2(mnt, 0)));
        wait_server(srv);
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
        sh->plus_bad = 0;

        // READDIRPLUS_AUTO: はじめから読むときと、前の読みのあとに LOOKUP したか、READDIRPLUS で覚えた名前を使った
        // ときだけ READDIRPLUS (見なおしの LOOKUP と、ない名前ではすすめない)
        for (int i = 0; i < 16; i++)
            sh->looked[i] = sh->forgot[i] = 0;
        init_flags = DO_READDIRPLUS | READDIRPLUS_AUTO;
        fd = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
        printf("mount auto: %s\n", err(mount("fusetest", mnt, "fuse", 0, opts)));
        srv = start(fd, 0, 0);
        close(fd);
        show();
        int d = open(at("dir"), O_RDONLY | O_DIRECTORY);
        dents(d, "dir", 24);
        dents(d, "dir", 24);
        show();
        pstat("stat dir/a", "dir/a");
        dents(d, "dir", 24);
        dents(d, "dir", 24);
        show();
        close(d);
        d = open(mnt, O_RDONLY | O_DIRECTORY);
        dents(d, "root", 24);
        dents(d, "root", 24);
        show();
        pstat("stat vol", "vol");
        pstat("stat nosuch", "nosuch");
        dents(d, "root", 24);
        show();
        drop_caches("2");
        drop_caches("2");
        pstat("stat hello", "hello");
        dents(d, "root", 24);
        dents(d, "root", 24);
        show();
        close(d);
        wait_srv("RELEASEDIR ");
        forgets("auto");
        printf("umount: %s\n", err(umount2(mnt, 0)));
        wait_server(srv);
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
        init_flags = 0;
    }

    printf("== writeback cache\n");
    {
        // WRITEBACK_CACHE: 書いたものはページのキャッシュにため (ページの一部だけなら、ファイルの終わりより前のところを先に
        // READ)、fsync、close (FLUSH の前)、msync、sync(2)、切りつめで WRITE_CACHE の WRITE と、更新時刻の SETATTR。
        // 大きさと更新時刻はカーネルのものを信じる (時刻はいまの時刻なので出さない)
        init_flags = WRITEBACK_CACHE;
        sh->wb = 1;
        fd = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
        printf("mount: %s\n", err(mount("fusetest", mnt, "fuse", 0, opts)));
        srv = start(fd, 0, 0);
        close(fd);
        show();
        struct stat st;
        char b[40] = "";
        int c = open(at("mapw"), O_RDWR);
        show();
        printf("pwrite 5 at 0: %s\n", err(pwrite(c, "HELLO", 5, 0)));
        show();
        printf("pwrite 3 at 20: %s\n", err(pwrite(c, "xyz", 3, 20)));
        fstat(c, &st);
        printf("size %lld\n", (long long)st.st_size);
        printf("pread: %s %.11s %.3s\n", err(pread(c, b, 30, 0)), b, b + 20);
        show();
        printf("fsync: %s\n", err(fsync(c)));
        show();
        static char w[4096];
        memset(w, 'w', sizeof w);
        printf("pwrite page 2: %s\n", err(pwrite(c, w, 4096, 8192)));
        fstat(c, &st);
        printf("size %lld\n", (long long)st.st_size);
        show();
        printf("ftruncate 10000: %s\n", err(ftruncate(c, 10000)));
        fstat(c, &st);
        printf("size %lld\n", (long long)st.st_size);
        show();
        int a = open(at("mapw"), O_WRONLY | O_APPEND);
        printf("append: %s\n", err(write(a, "tail\n", 5)));
        fstat(a, &st);
        printf("size %lld\n", (long long)st.st_size);
        show();
        printf("close append: %s\n", err(close(a)));
        show();
        printf("close: %s\n", err(close(c)));
        show();
        printf("stat: %s\n", err(stat(at("mapw"), &st)));
        printf("size %lld blocks %lld\n", (long long)st.st_size, (long long)st.st_blocks);
        show();
        c = open(at("mapw"), O_RDWR);
        char *p = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, c, 0);
        printf("mmap: %s\n", p == MAP_FAILED ? err(-1) : "ok");
        if (p != MAP_FAILED) {
            p[1] = 'M';
            printf("msync: %s\n", err(msync(p, 4096, MS_SYNC)));
            show();
            munmap(p, 4096);
        }
        // mtime が写しで書いた時刻から変わるように (同じ jiffy のうちなら Linux は時刻を汚さず、sync で SETATTR を送らない)
        usleep(20000);
        printf("pwrite 1 at 2: %s\n", err(pwrite(c, "S", 1, 2)));
        sync();
        printf("sync\n");
        show();
        close(c);
        show();
        printf("umount: %s\n", err(umount2(mnt, 0)));
        wait_server(srv);
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
        sh->wb = 0;
        init_flags = 0;
    }

    printf("== posix acl xattrs\n");
    {
        // INIT に POSIX_ACL がなくても、system.posix_acl_access と _default は ACL として (Linux の vfs_get_acl と
        // vfs_set_acl: 形をたしかめ、見せる形にしなおす。GETXATTR はページの大きさで、SETXATTR の flags は 0)
        const char *A = "system.posix_acl_access", *D = "system.posix_acl_default";
        fd = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
        printf("mount: %s\n", err(mount("fusetest", mnt, "fuse", 0, opts)));
        srv = start(fd, 0, 0);
        close(fd);
        show();
        acl_get("get hello", at("hello"), A, 256);
        acl_get("get hello size 0", at("hello"), A, 0);
        acl_get("get hello size 10", at("hello"), A, 10);
        acl_get("get hello default", at("hello"), D, 256);
        acl_get("get keep (version 3)", at("keep"), A, 256);
        acl_get("get vol (14 bytes)", at("vol"), A, 256);
        show();
        const struct acl_ent ok[] = {{ACL_UO, 6, 0}, {ACL_U, 4, 1000}, {ACL_GO, 4, 0}, {ACL_M, 6, 0}, {ACL_O, 0, 0}};
        acl_set("set XATTR_CREATE", at("hello"), A, 2, ok, 5, XATTR_CREATE);
        acl_get("get after set", at("hello"), A, 256);
        acl_set("set version 3", at("hello"), A, 3, ok, 5, 0);
        printf("set 7 bytes: %s\n", err(setxattr(at("hello"), A, "\2\0\0\0\1\0\6", 7, 0)));
        printf("set 2 bytes: %s\n", err(setxattr(at("hello"), A, "\2\0", 2, 0)));
        const struct acl_ent order[] = {{ACL_GO, 4, 0}, {ACL_UO, 6, 0}, {ACL_O, 0, 0}};
        acl_set("set group before owner", at("hello"), A, 2, order, 3, 0);
        const struct acl_ent nomask[] = {{ACL_UO, 6, 0}, {ACL_U, 4, 1000}, {ACL_GO, 4, 0}, {ACL_O, 0, 0}};
        acl_set("set user without mask", at("hello"), A, 2, nomask, 4, 0);
        const struct acl_ent badid[] = {{ACL_UO, 6, 0}, {ACL_U, 4, -1}, {ACL_GO, 4, 0}, {ACL_M, 6, 0}, {ACL_O, 0, 0}};
        acl_set("set user -1", at("hello"), A, 2, badid, 5, 0);
        const struct acl_ent badperm[] = {{ACL_UO, 016, 0}, {ACL_GO, 4, 0}, {ACL_O, 0, 0}};
        acl_set("set perm 016", at("hello"), A, 2, badperm, 3, 0);
        const struct acl_ent badtag[] = {{ACL_UO, 6, 0}, {0x40, 4, 0}, {ACL_O, 0, 0}};
        acl_set("set tag 0x40", at("hello"), A, 2, badtag, 3, 0);
        const struct acl_ent min[] = {{ACL_UO, 6, 9}, {ACL_GO, 4, 9}, {ACL_O, 4, 9}};
        acl_set("set minimal", at("hello"), A, 2, min, 3, XATTR_REPLACE);
        acl_set("set default on a file", at("hello"), D, 2, min, 3, 0);
        acl_set("set default header only on a file", at("hello"), D, 2, NULL, 0, 0);
        acl_set("set default on dir", at("dir"), D, 2, min, 3, 0);
        acl_set("set header only", at("hello"), A, 2, NULL, 0, 0);
        printf("set empty: %s\n", err(setxattr(at("hello"), A, "", 0, 0)));
        printf("remove access: %s\n", err(removexattr(at("hello"), A)));
        printf("remove default on a file: %s\n", err(removexattr(at("hello"), D)));
        printf("set system.foo: %s\n", err(setxattr(at("hello"), "system.foo", "x", 1, 0)));
        acl_get("get system.posix_acl_foo", at("hello"), "system.posix_acl_foo", 256);
        show();
        printf("umount: %s\n", err(umount2(mnt, 0)));
        wait_server(srv);
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
    }

    printf("== posix acl\n");
    {
        // INIT の答えに POSIX_ACL: default_permissions になり、ほかの人の許しは system.posix_acl_access の ACL でも
        // (Linux の acl_permission_check と check_acl: 聞いた ACL は覚え、属性を聞きなおすときと SETATTR、ACL を書いた
        // ときに忘れる)。uid 1000 は hello (0644) に ACL の USER 1000 rw で書ける
        init_flags = POSIX_ACL;
        sh->wb = 1;
        fd = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0,allow_other", fd);
        printf("mount: %s\n", err(mount("fusetest", mnt, "fuse", 0, opts)));
        srv = start(fd, 0, 0);
        close(fd);
        // 根の属性 (attr_valid 0) が古くなってから見る (同じ jiffy のうちなら Linux は聞きなおさない: ゆれないように)
        usleep(20000);
        show();
        mountinfo();
        for (int round = 0; round < 3; round++) {
            pid_t c = fork();
            if (c == 0) {
                if (setgroups(0, NULL) || setresgid(1000, 1000, 1000) || setresuid(1000, 1000, 1000))
                    _exit(9);
                int f = open(at("hello"), O_WRONLY);
                printf("uid 1000: open hello O_WRONLY: %s\n", f >= 0 ? "ok" : err(f));
                if (f >= 0)
                    close(f);
                if (round == 0) {
                    f = open(at("hello"), O_RDWR);
                    printf("uid 1000: open hello O_RDWR again: %s\n", f >= 0 ? "ok" : err(f));
                    if (f >= 0)
                        close(f);
                    printf("uid 1000: access hello X_OK: %s\n", err(access(at("hello"), X_OK)));
                    f = open(at("dir/a"), O_RDONLY);
                    printf("uid 1000: open dir/a: %s\n", f >= 0 ? "ok" : err(f));
                    f = open(at("dir/a"), O_RDONLY);
                    printf("uid 1000: open dir/a again: %s\n", f >= 0 ? "ok" : err(f));
                    f = open(at("keep"), O_RDONLY);
                    printf("uid 1000: open keep (version 3): %s\n", f >= 0 ? "ok" : err(f));
                    if (f >= 0)
                        close(f);
                    acl_get("uid 1000: get hello", at("hello"), "system.posix_acl_access", 256);
                    const struct acl_ent min[] = {{ACL_UO, 6, 0}, {ACL_GO, 4, 0}, {ACL_O, 4, 0}};
                    acl_set("uid 1000: set hello", at("hello"), "system.posix_acl_access", 2, min, 3, 0);
                }
                _exit(0);
            }
            int st;
            waitpid(c, &st, 0);
            show();
            if (round == 0) {
                printf("chmod hello: %s\n", err(chmod(at("hello"), 0644)));
                show();
            } else if (round == 1) {
                const struct acl_ent min[] = {{ACL_UO, 6, 0}, {ACL_GO, 4, 0}, {ACL_O, 4, 0}};
                acl_set("set hello without user 1000", at("hello"), "system.posix_acl_access", 2, min, 3, 0);
                pstat("stat hello", "hello");
                show();
            }
        }
        printf("umount: %s\n", err(umount2(mnt, 0)));
        wait_server(srv);
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
        sh->wb = 0;
        init_flags = 0;
    }

    printf("== setxattr ext\n");
    {
        // INIT の答えの SETXATTR_EXT (7.33): SETXATTR の頭が 16 バイト (size、flags、setxattr_flags、pad)。POSIX_ACL の
        // サーバーには、ACL を書く人がファイルのグループでも CAP_FSETID もなければ setxattr_flags に ACL_KILL_SGID (1)
        // (Linux の fuse_set_acl の in_group_or_capable)。POSIX_ACL でなければつけない
        const struct acl_ent min[] = {{ACL_UO, 6, 0}, {ACL_GO, 4, 0}, {ACL_O, 4, 0}};
        for (int round = 0; round < 2; round++) {
            init_flags = SETXATTR_EXT | (round == 0 ? POSIX_ACL : 0);
            fd = open("/dev/fuse", O_RDWR);
            snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0,allow_other", fd);
            printf("mount (%s): %s\n", round == 0 ? "POSIX_ACL" : "no POSIX_ACL", err(mount("fusetest", mnt, "fuse", 0, opts)));
            srv = start(fd, 0, 0);
            close(fd);
            usleep(20000);
            acl_set("root: set hello", at("hello"), "system.posix_acl_access", 2, min, 3, 0);
            for (int c = 0; c < 2; c++) {
                // root のまま effective から CAP_FSETID を落とす。c 1 はグループも 1000 に (hello のグループは 0)
                pid_t p = fork();
                if (p == 0) {
                    if (c == 1 && (setgroups(0, NULL) || setresgid(1000, 1000, 1000)))
                        _exit(9);
                    struct __user_cap_header_struct ch = {_LINUX_CAPABILITY_VERSION_3, 0};
                    struct __user_cap_data_struct cd[2];
                    syscall(SYS_capget, &ch, cd);
                    cd[0].effective &= ~(1u << CAP_FSETID);
                    if (syscall(SYS_capset, &ch, cd))
                        printf("capset: %s\n", err(-1));
                    acl_set(c ? "gid 1000 without CAP_FSETID: set hello" : "gid 0 without CAP_FSETID: set hello", at("hello"),
                            "system.posix_acl_access", 2, min, 3, 0);
                    if (c == 1)
                        printf("gid 1000 without CAP_FSETID: remove hello: %s\n", err(removexattr(at("hello"), "system.posix_acl_access")));
                    fflush(stdout);
                    _exit(0);
                }
                int st;
                waitpid(p, &st, 0);
                if (!WIFEXITED(st) || WEXITSTATUS(st))
                    printf("child %d: status %#x\n", c, st);
            }
            show();
            printf("umount: %s\n", err(umount2(mnt, 0)));
            wait_server(srv);
            __sync_synchronize();
            for (; shown < sh->n; shown++)
                printf("  srv: %s\n", sh->line[shown]);
        }
        init_flags = 0;
    }

    printf("== notify\n");
    {
        // サーバーの知らせ (Linux の fs/fuse/notify.c)。この段は親も /dev/fuse の口を持って書く (サーバーが要求に答えている
        // あいだに書くと、その要求がとっているロックを待ちあうことがある)
        for (int i = 0; i < 16; i++)
            sh->looked[i] = sh->forgot[i] = 0;
        fd = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
        printf("mount: %s\n", err(mount("fusetest", mnt, "fuse", 0, opts)));
        srv = start(fd, 0, 0);
        int nfd = fd;
        show();
        char b[128];
        struct stat st;
        int h = open(at("hello"), O_RDONLY);
        printf("pread hello: %s\n", err(pread(h, b, 12, 0)));
        printf("pread hello again: %s\n", err(pread(h, b, 12, 0)));
        show();

        // INVAL_INODE: 属性を捨てる。off が 0 より小さくなければ、そこからのページも (len が 0 以下なら終わりまで)
        struct {
            uint64_t ino;
            int64_t off, len;
        } ii = {2, -1, 0};
        notify(nfd, "inval_inode attrs only", N_INVAL_INODE, &ii, sizeof ii);
        printf("pread hello: %s\n", err(pread(h, b, 12, 0)));
        printf("fstat hello: %s size %lld\n", err(fstat(h, &st)), (long long)st.st_size);
        show();
        ii.off = 0;
        notify(nfd, "inval_inode pages", N_INVAL_INODE, &ii, sizeof ii);
        printf("pread hello: %s\n", err(pread(h, b, 12, 0)));
        show();
        ii.ino = 99;
        notify(nfd, "inval_inode unknown nodeid", N_INVAL_INODE, &ii, sizeof ii);
        notify(nfd, "inval_inode short", N_INVAL_INODE, &ii, 16);

        // STORE: ページのキャッシュに書く (ファイルの終わりより先なら大きさも)。ないページは、はじめからまるごとか、
        // 終わりまでのときだけ覚える
        struct {
            uint64_t nodeid, offset;
            uint32_t size, padding;
            char data[16];
        } so = {2, 0, 6, 0, "HELLO!"};
        notify(nfd, "store hello at 0", N_STORE, &so, 24 + 6);
        printf("pread hello: %s %.12s", err(pread(h, b, 12, 0)), b);
        so.offset = 12;
        so.size = 5;
        memcpy(so.data, "MORE\n", 5);
        notify(nfd, "store past the end", N_STORE, &so, 24 + 5);
        memset(b, 0, sizeof b);
        ssize_t n = pread(h, b, 17, 0);
        printf("pread hello 17: %s %.17s", err(n), b);
        so.offset = 8192;
        so.size = 4;
        memcpy(so.data, "far\n", 4);
        notify(nfd, "store far page", N_STORE, &so, 24 + 4);
        memset(b, 0, sizeof b);
        n = pread(h, b, 4, 8192);
        printf("pread hello at 8192: %s %.4s", err(n), b);
        show();
        printf("fstat hello: %s size %lld\n", err(fstat(h, &st)), (long long)st.st_size);
        printf("pread hello: %s\n", err(pread(h, b, 12, 0)));
        show();
        so.offset = 4096;
        so.size = 3;
        notify(nfd, "store hello, size does not match", N_STORE, &so, 24 + 4);
        so.nodeid = 1;
        notify(nfd, "store root dir", N_STORE, &so, 24 + 3);
        so.nodeid = 99;
        notify(nfd, "store unknown nodeid", N_STORE, &so, 24 + 3);

        // RETRIEVE: キャッシュにあるページを NOTIFY_REPLY (unique はサーバーが決めたもの) で返す。はじめのないページの前まで
        struct {
            uint64_t notify_unique, nodeid, offset;
            uint32_t size, padding;
        } ro = {0x1234, 2, 0, 100, 0};
        notify(nfd, "retrieve hello", N_RETRIEVE, &ro, sizeof ro);
        ro.offset = 4;
        ro.size = 4;
        notify(nfd, "retrieve hello 4 at 4", N_RETRIEVE, &ro, sizeof ro);
        ro.offset = 100;
        notify(nfd, "retrieve hello past the end", N_RETRIEVE, &ro, sizeof ro);
        pstat("stat keep", "keep");
        ro.nodeid = 9;
        ro.offset = 0;
        notify(nfd, "retrieve keep, not cached", N_RETRIEVE, &ro, sizeof ro);
        ro.nodeid = 1;
        notify(nfd, "retrieve root dir", N_RETRIEVE, &ro, sizeof ro);
        ro.nodeid = 99;
        notify(nfd, "retrieve unknown nodeid", N_RETRIEVE, &ro, sizeof ro);
        notify(nfd, "retrieve short", N_RETRIEVE, &ro, 24);
        show();

        // INVAL_ENTRY: 名前の覚えを捨てる (EXPIRE_ONLY なら期限を切るだけ)。覚えていない名前は ENOENT
        struct {
            uint64_t parent;
            uint32_t namelen, flags;
            char name[1200];
        } ie = {1, 5, 0, "hello"};
        pstat("stat hello", "hello");
        notify(nfd, "inval_entry hello", N_INVAL_ENTRY, &ie, 16 + 6);
        pstat("stat hello", "hello");
        show();
        ie.flags = EXPIRE_ONLY;
        notify(nfd, "inval_entry hello, expire only", N_INVAL_ENTRY, &ie, 16 + 6);
        pstat("stat hello", "hello");
        show();
        ie.flags = 0;
        ie.name[5] = 'X';
        notify(nfd, "inval_entry hello, no NUL", N_INVAL_ENTRY, &ie, 16 + 6);
        ie.name[5] = 0;
        notify(nfd, "inval_entry hello, not cached now", N_INVAL_ENTRY, &ie, 16 + 6);
        notify(nfd, "inval_entry hello, size does not match", N_INVAL_ENTRY, &ie, 16 + 8);
        ie.parent = 2;
        notify(nfd, "inval_entry in a file", N_INVAL_ENTRY, &ie, 16 + 6);
        ie.parent = 99;
        notify(nfd, "inval_entry unknown parent", N_INVAL_ENTRY, &ie, 16 + 6);
        ie.parent = 1;
        memset(ie.name, 'n', sizeof ie.name);
        ie.namelen = 1100;
        ie.name[1100] = 0;
        notify(nfd, "inval_entry name 1100", N_INVAL_ENTRY, &ie, 16 + 1101);
        ie.namelen = 300;
        ie.name[300] = 0;
        notify(nfd, "inval_entry name 300", N_INVAL_ENTRY, &ie, 16 + 301);
        show();

        // DELETE: 名前を捨て、child が合えば inode のリンクを 0 に (合わなければ ENOENT。名前はもう捨てている)
        struct {
            uint64_t parent, child;
            uint32_t namelen, padding;
            char name[16];
        } de = {4, 2, 1, 0, "a"};
        pstat("stat dir/a", "dir/a");
        notify(nfd, "delete dir/a, wrong child", N_DELETE, &de, 24 + 2);
        pstat("stat dir/a", "dir/a");
        int fa = open(at("dir/a"), O_RDONLY);
        de.child = 5;
        notify(nfd, "delete dir/a", N_DELETE, &de, 24 + 2);
        printf("fstat dir/a: %s nlink %lu\n", err(fstat(fa, &st)), (unsigned long)st.st_nlink);
        close(fa);
        pstat("stat dir/a", "dir/a");
        de.child = 0;
        notify(nfd, "delete dir/a, child 0", N_DELETE, &de, 24 + 2);
        de.parent = 99;
        notify(nfd, "delete unknown parent", N_DELETE, &de, 24 + 2);
        show();

        // INC_EPOCH: それまでに覚えた名前はみな見なおす
        pstat("stat hello", "hello");
        pstat("stat dir/a", "dir/a");
        show();
        notify(nfd, "inc_epoch", N_INC_EPOCH, NULL, 0);
        pstat("stat hello", "hello");
        pstat("stat dir/a", "dir/a");
        show();
        notify(nfd, "inc_epoch with 8 bytes", N_INC_EPOCH, &ii, 8);
        pstat("stat hello", "hello");
        show();

        // PRUNE: 使われていない名前を捨てる (だれも持たなくなった inode は FORGET で返る)
        close(h);
        show();
        forgets("before prune");
        struct {
            uint32_t count, padding;
            uint64_t spare;
            uint64_t ids[3];
        } pr = {3, 0, 0, {2, 4, 99}};
        notify(nfd, "prune hello, dir, 99", N_PRUNE, &pr, 16 + 24);
        show();
        forgets("after prune");
        notify(nfd, "prune, size does not match", N_PRUNE, &pr, 16 + 16);

        // RESEND: 答えていない要求を、unique に UNIQUE_RESEND をつけて送りなおす
        sh->resend = 1;
        __sync_synchronize();
        readall("vol", 4096, 1);
        show();

        // POLL (kh を見て起こす。覚えていない kh は何もしない) と、知らない番号
        uint64_t kh = 12345;
        notify(nfd, "poll wakeup, unknown kh", N_POLL, &kh, 8);
        notify(nfd, "poll wakeup, short", N_POLL, &kh, 4);
        notify(nfd, "code 0", 0, NULL, 0);
        notify(nfd, "code 99", 99, NULL, 0);
        notify(nfd, "code -1", -1, NULL, 0);
        printf("umount: %s\n", err(umount2(mnt, 0)));
        close(nfd);
        wait_server(srv);
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
        forgets("after umount");
    }

    printf("== poll\n");
    {
        // ふつうのファイルの poll / select / epoll はサーバーに聞く (Linux の fuse_file_poll)。待つ人がいれば flags の
        // SCHEDULE_NOTIFY (1) で起こしを頼み、サーバーは NOTIFY_POLL (kh) で起こす。kh は開いた口の番号
        fd = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
        printf("mount: %s\n", err(mount("fusetest", mnt, "fuse", 0, opts)));
        srv = start(fd, 0, 0);
        int nfd = fd;
        show();
        int h = open(at("hello"), O_RDONLY);
        int k = open(at("keep"), O_RDWR);
        show();
        struct pollfd p[2];
        // タイムアウト 0 は待たない (flags 0)。答えのうち、頼んだビットと ERR、HUP だけ
        sh->poll_rev = POLLIN | POLLOUT | POLLPRI | POLLHUP;
        p[0] = (struct pollfd){h, POLLIN, 0};
        p[1] = (struct pollfd){k, POLLOUT | POLLPRI | POLLRDHUP, 0};
        poll_show("poll hello IN, keep OUT PRI RDHUP, timeout 0", p, 2, 0);
        show();
        // 待つ (flags 1)。はじめは何もない。サーバーは少し待ってから、読めるようにして起こす
        sh->poll_rev = 0;
        sh->poll_wake = 1;
        poll_show("poll hello IN, wait", p, 1, 3000);
        show();
        // 先に見つかったものがあれば、あとに聞くものは待つ人にならない (flags 0)
        int pp[2];
        printf("pipe: %s\n", err(pipe(pp)));
        printf("write pipe: %s\n", err(write(pp[1], "x", 1)));
        sh->poll_rev = POLLOUT;
        p[0] = (struct pollfd){pp[0], POLLIN, 0};
        p[1] = (struct pollfd){h, POLLIN | POLLOUT, 0};
        poll_show("poll pipe, hello", p, 2, 3000);
        p[0] = (struct pollfd){h, POLLIN | POLLOUT, 0};
        p[1] = (struct pollfd){pp[0], POLLIN, 0};
        poll_show("poll hello, pipe", p, 2, 3000);
        show();
        // select: 聞くビットは、例外の印と、読むなら POLLIN_SET、書くなら POLLOUT_SET
        sh->poll_rev = POLLIN | POLLPRI;
        select_show("select hello r, timeout 0", h, 1, 0, 0, 0);
        select_show("select hello w x, timeout 0", h, 0, 1, 1, 0);
        select_show("select hello r w x", h, 1, 1, 1, 1000);
        show();
        // ディレクトリは聞かない (いつも読み書きできる)。epoll にも入れられない
        int d = open(at("dir"), O_RDONLY | O_DIRECTORY);
        p[0] = (struct pollfd){d, POLLIN | POLLOUT, 0};
        poll_show("poll dir", p, 1, 0);
        int ep = epoll_create1(0);
        struct epoll_event ev = {EPOLLIN, {.u64 = 7}};
        printf("epoll add dir: %s\n", err(epoll_ctl(ep, EPOLL_CTL_ADD, d, &ev)));
        show();
        // epoll: 入れたとき・変えたときに聞き (flags 1)、待つたびに ready list にいるもの (前に知らせたもの、起こされた
        // もの) だけを聞く
        sh->poll_rev = POLLIN;
        printf("epoll add hello: %s\n", err(epoll_ctl(ep, EPOLL_CTL_ADD, h, &ev)));
        ewait_show("epoll wait", ep, 0);
        ewait_show("epoll wait again", ep, 0);
        sh->poll_rev = 0;
        ewait_show("epoll wait, not ready", ep, 0);
        ewait_show("epoll wait, not on the ready list", ep, 0);
        show();
        sh->poll_rev = POLLIN;
        uint64_t kh = sh->kh;
        notify(nfd, "poll wakeup hello", N_POLL, &kh, 8);
        ewait_show("epoll wait after wakeup", ep, 0);
        show();
        // EPOLLET: 知らせたら ready list から外れる
        ev.events = EPOLLIN | EPOLLET;
        printf("epoll mod hello ET: %s\n", err(epoll_ctl(ep, EPOLL_CTL_MOD, h, &ev)));
        ewait_show("epoll wait ET", ep, 0);
        ewait_show("epoll wait ET again", ep, 0);
        show();
        // ONESHOT: 知らせたら止まる (起こされても聞かない)
        ev.events = EPOLLIN | EPOLLONESHOT;
        printf("epoll mod hello ONESHOT: %s\n", err(epoll_ctl(ep, EPOLL_CTL_MOD, h, &ev)));
        ewait_show("epoll wait ONESHOT", ep, 0);
        notify(nfd, "poll wakeup hello", N_POLL, &kh, 8);
        ewait_show("epoll wait ONESHOT again", ep, 0);
        show();
        // 眠って待つ: サーバーが起こす
        ev.events = EPOLLIN;
        sh->poll_rev = 0;
        sh->poll_wake = 1;
        printf("epoll mod hello: %s\n", err(epoll_ctl(ep, EPOLL_CTL_MOD, h, &ev)));
        ewait_show("epoll wait, woken by the server", ep, 3000);
        show();
        // 外すと待つ人でなくなる (flags 0)
        printf("epoll del hello: %s\n", err(epoll_ctl(ep, EPOLL_CTL_DEL, h, NULL)));
        p[0] = (struct pollfd){h, POLLIN, 0};
        poll_show("poll hello after del, timeout 0", p, 1, 0);
        show();
        // サーバーのエラーは POLLERR。ENOSYS なら、それからは聞かずにいつも読み書きできる
        sh->poll_err = -EIO;
        poll_show("poll hello, server EIO", p, 1, 0);
        sh->poll_err = -ENOSYS;
        poll_show("poll hello, server ENOSYS", p, 1, 0);
        poll_show("poll hello again", p, 1, 0);
        sh->poll_err = 0;
        show();
        close(ep);
        close(pp[0]);
        close(pp[1]);
        close(d);
        close(k);
        close(h);
        show();
        printf("umount: %s\n", err(umount2(mnt, 0)));
        close(nfd);
        wait_server(srv);
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
    }

    printf("== poll, umount -f\n");
    {
        // つながりが切れたら、poll で待つ人は起こされ、聞きなおすと POLLERR (Linux の fuse_end_polls)
        fd = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
        printf("mount: %s\n", err(mount("fusetest", mnt, "fuse", 0, opts)));
        srv = start(fd, 0, 0);
        close(fd);
        int h = open(at("hello"), O_RDONLY);
        sh->poll_rev = 0;
        int before = sh->polls;
        pid_t c = fork();
        if (c == 0) {
            struct pollfd p = {h, POLLIN, 0};
            int r = poll(&p, 1, 5000);
            printf("poll hello, umount -f: %s %#x\n", err(r), p.revents);
            _exit(0);
        }
        for (int i = 0; i < 500 && sh->polls == before; i++)
            usleep(10000);
        usleep(100000);
        umount2(mnt, MNT_FORCE);
        int st;
        waitpid(c, &st, 0);
        close(h);
        wait_server(srv);
        umount2(mnt, MNT_DETACH);
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
    }

    printf("== umount -f, server does not answer\n");
    {
        // MNT_FORCE は外せるかを見る前につながりを切る (Linux の fuse_umount_begin): 答えを待っていた人は ECONNABORTED、
        // サーバーの read は ENODEV。外れたかは、待っていた人がもう出ていたかしだいなので出さず、MNT_DETACH で外す
        fd = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
        printf("mount: %s\n", err(mount("fusetest", mnt, "fuse", 0, opts)));
        srv = start(fd, 0, 0);
        close(fd);
        pid_t c = fork();
        if (c == 0) {
            struct stat st;
            printf("stat hang: %s\n", err(lstat(at("hang"), &st)));
            _exit(0);
        }
        for (int i = 0; i < 500 && !sh->hung; i++)
            usleep(10000);
        usleep(50000);
        umount2(mnt, MNT_FORCE);
        int st;
        waitpid(c, &st, 0);
        wait_server(srv);
        umount2(mnt, MNT_DETACH);
        FILE *m = fopen("/proc/self/mounts", "r");
        char line[1024];
        int still = 0;
        while (m && fgets(line, sizeof line, m))
            still |= strstr(line, mnt) != NULL;
        if (m)
            fclose(m);
        printf("mounted after: %s\n", still ? "yes" : "no");
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
    }

    printf("== fusectl\n");
    {
        // /sys/fs/fuse/connections (Linux の fs/fuse/control.c): つながりごとのディレクトリ (名前はマウントのデバイスの番号) に
        // waiting、abort、max_background、congestion_threshold。ファイルシステムは 1 つだけで、どこにマウントしても同じ
        struct stat cs;
        int r = stat("/sys/fs/fuse/connections", &cs);
        printf("stat /sys/fs/fuse/connections: %s mode %o\n", err(r), r == 0 ? cs.st_mode : 0);
        snprintf(ctlmnt, sizeof ctlmnt, "%s/fuse-ctl", base);
        mkdir(ctlmnt, 0755);
        printf("mount fusectl: %s\n", err(mount("fusectl", ctlmnt, "fusectl", 0, NULL)));
        struct statfs sf;
        r = statfs(ctlmnt, &sf);
        printf("statfs: %s magic %#lx\n", err(r), r == 0 ? (unsigned long)sf.f_type : 0);
        ctl_note_pre();
        ctl_list("ls before", ".");
        ctl_stat(".");

        // A: root のつながり (INIT で上限を答えないので、前からの 12 と 9)。INIT は数えない
        fd = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
        printf("mount A: %s\n", err(mount("fusetest", mnt, "fuse", 0, opts)));
        ctl_a = ctl_dev(mnt);
        ctl_read("A/waiting");
        srv = start(fd, 0, 0);
        close(fd);
        struct stat ms;
        r = stat(mnt, &ms);
        printf("stat A: %s, the dir is named by st_dev: %s\n", err(r),
               r == 0 && (major(ms.st_dev) << 20 | minor(ms.st_dev)) == ctl_a ? "yes" : "no");

        // B: user_id 1000 のつながり (INIT で 100 と 50)。ディレクトリとファイルの持ち主は 1000。root でなければ、上限は RAM で決まる
        // 上限 (Linux の max_user_bgreq) まで
        sh->init_bg = 100;
        sh->init_cong = 50;
        int fd2 = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=1000,group_id=1000", fd2);
        printf("mount B: %s\n", err(mount("fusetest", mnt2, "fuse", 0, opts)));
        ctl_b = ctl_dev(mnt2);
        pid_t srv2 = start(fd2, 0, 0);
        close(fd2);
        pid_t c = fork();
        if (c == 0) {
            if (setresgid(1000, 1000, 1000) || setresuid(1000, 1000, 1000))
                _exit(1);
            printf("uid 1000: stat B: %s\n", err(stat(mnt2, &ms)));
            ctl_read("B/max_background");
            ctl_write("B/max_background", "50", 2);
            ctl_write("B/max_background", "65535", 5);
            ctl_read("B/max_background");
            ctl_read("A/waiting");
            ctl_stat("A");
            _exit(0);
        }
        int st;
        waitpid(c, &st, 0);
        sh->init_bg = sh->init_cong = 0;
        ctl_list("ls", ".");
        ctl_stat(".");
        ctl_stat("A");
        ctl_stat("B");
        ctl_list("ls A", "A");
        const char *files[] = {"waiting", "abort", "max_background", "congestion_threshold"};
        char rel[64];
        for (int i = 0; i < 4; i++) {
            snprintf(rel, sizeof rel, "A/%s", files[i]);
            ctl_stat(rel);
        }
        ctl_stat("B/max_background");
        ctl_stat("A/nothing");
        ctl_stat("12345");
        ctl_read("A/waiting");
        ctl_read("A/max_background");
        ctl_read("A/congestion_threshold");
        ctl_read("B/congestion_threshold");
        ctl_read("A/abort");
        ctl_write("A/waiting", "1", 1);

        // 上限を書く (kstrtoul: 頭に +、0x は 16 進、0 は 8 進、終わりに改行 1 つまで。NUL で終わり。あふれたら ERANGE)
        static const struct {
            const char *s;
            size_t len;
        } ws[] = {{"20", 2}, {"0x20\n", 5}, {"010", 3}, {"+7", 2}, {"0", 1}, {"65535", 5}, {"65536", 5}, {"abc", 3}, {"12x", 3},
                  {"12\n\n", 4}, {"-1", 2}, {" 5", 2}, {"", 0}, {"+", 1}, {"0x", 2}, {"08", 2}, {"0X1f", 4}, {"13\0junk", 8},
                  {"99999999999999999999999", 23}, {"99999999999999999999999x", 24}};
        for (size_t i = 0; i < sizeof ws / sizeof ws[0]; i++) {
            ctl_write("A/max_background", ws[i].s, ws[i].len);
            ctl_read("A/max_background");
        }
        char longv[80];
        memset(longv, '0', sizeof longv);
        longv[sizeof longv - 1] = '9';
        ctl_write("A/congestion_threshold", longv, sizeof longv);
        ctl_read("A/congestion_threshold");
        longv[65] = '7';
        ctl_write("A/congestion_threshold", longv, sizeof longv);
        ctl_read("A/congestion_threshold");
        ctl_write("A/max_background", "12", 2);
        // 読んだあとは位置が 0 でないので EINVAL
        int f = open(ctl_path("A/congestion_threshold"), O_RDWR);
        ctl_read_fd("read", f);
        ctl_write_fd("write after read", f, "5", 1);
        close(f);

        // 作る、消す、名前を変える
        printf("mkdir: %s\n", err(mkdir(ctl_path("x"), 0755)));
        printf("mkdir in A: %s\n", err(mkdir(ctl_path("A/x"), 0755)));
        printf("creat: %s\n", err(open(ctl_path("x"), O_CREAT | O_WRONLY, 0644)));
        printf("creat in A: %s\n", err(open(ctl_path("A/x"), O_CREAT | O_WRONLY, 0644)));
        printf("symlink: %s\n", err(symlink("y", ctl_path("x"))));
        printf("unlink A/waiting: %s\n", err(unlink(ctl_path("A/waiting"))));
        printf("rmdir A: %s\n", err(rmdir(ctl_path("A"))));
        char from[400];
        snprintf(from, sizeof from, "%s", ctl_path("A/waiting"));
        printf("rename A/waiting: %s\n", err(rename(from, ctl_path("A/w2"))));
        f = open(ctl_path("A/max_background"), O_WRONLY | O_TRUNC);
        // (fd の番号は出さない: 手本の Linux は 3 から 5 にテストの入れ物を開いている)
        printf("open O_TRUNC: %s\n", err(f < 0 ? f : 0));
        if (f >= 0)
            close(f);
        ctl_read("A/max_background");

        // waiting: 答えを待つ要求の数。abort で切る (umount -f と同じ)
        sh->hung = 0;
        c = fork();
        if (c == 0) {
            struct stat s;
            _exit(lstat(at("hang"), &s) < 0 ? errno : 0);
        }
        for (int i = 0; i < 500 && !sh->hung; i++)
            usleep(10000);
        usleep(50000);
        ctl_read("A/waiting");
        ctl_write("A/abort", "x", 1);
        waitpid(c, &st, 0);
        errno = WEXITSTATUS(st);
        printf("stat hang: %s\n", err(errno ? -1 : 0));
        ctl_read("A/waiting");
        printf("stat A after abort: %s\n", err(stat(mnt, &ms)));
        wait_server(srv);
        ctl_list("ls A after abort", "A");

        // 外すと消える。開いたままのファイルは、読むと 0 バイト、書くと (数なら) 何もせずに長さ
        int keep = open(ctl_path("A/max_background"), O_RDWR);
        int keepw = open(ctl_path("A/waiting"), O_RDONLY);
        printf("umount A: %s\n", err(umount2(mnt, 0)));
        ctl_list("ls after umount A", ".");
        ctl_stat(".");
        ctl_stat("A");
        ctl_read_fd("read kept max_background", keep);
        ctl_read_fd("read kept waiting", keepw);
        ctl_write_fd("write kept", keep, "5", 1);
        ctl_write_fd("write kept", keep, "abc", 3);
        close(keep);
        close(keepw);
        printf("umount B: %s\n", err(umount2(mnt2, 0)));
        wait_server(srv2);
        ctl_list("ls after umount B", ".");
        printf("umount fusectl: %s\n", err(umount2(ctlmnt, 0)));
        rmdir(ctlmnt);
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
    }
    printf("== syncfs, HAS_SYNCFS\n");
    {
        // INIT の答えの HAS_SYNCFS (7.47): sync と syncfs を SYNCFS で知らせる。/dev/fuse を CAP_SYS_ADMIN で開いたつながり
        // だけ (ほかは INIT で知らせず、答えにあっても送らない: Linux の fuse_syncfs_enable)
        init_flags2 = HAS_SYNCFS2;
        for (int round = 0; round < 2; round++) {
            // 2 回目は effective から CAP_SYS_ADMIN を落として開く
            struct __user_cap_header_struct ch = {_LINUX_CAPABILITY_VERSION_3, 0};
            struct __user_cap_data_struct cd[2];
            syscall(SYS_capget, &ch, cd);
            if (round == 1) {
                cd[0].effective &= ~(1u << CAP_SYS_ADMIN);
                if (syscall(SYS_capset, &ch, cd))
                    printf("capset: %s\n", err(-1));
            }
            fd = open("/dev/fuse", O_RDWR);
            if (round == 1) {
                cd[0].effective |= 1u << CAP_SYS_ADMIN;
                if (syscall(SYS_capset, &ch, cd))
                    printf("capset back: %s\n", err(-1));
            }
            printf("%s\n", round ? "opened without CAP_SYS_ADMIN" : "opened by root");
            snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
            printf("mount: %s\n", err(mount("fusetest", mnt, "fuse", 0, opts)));
            srv = start(fd, 0, 0);
            close(fd);
            show();
            int rf = open(mnt, O_RDONLY | O_DIRECTORY);
            printf("syncfs: %s\n", err(syncfs(rf)));
            show();
            sync();
            printf("sync\n");
            show();
            close(rf);
            wait_srv("RELEASEDIR");
            printf("umount: %s\n", err(umount2(mnt, 0)));
            wait_server(srv);
            __sync_synchronize();
            for (; shown < sh->n; shown++)
                printf("  srv: %s\n", sh->line[shown]);
        }
        init_flags2 = 0;
    }

    printf("== fuseblk\n");
    {
        // fuseblk (Linux の fuseblk_fs_type: ntfs-3g、exfat-fuse): もとはブロック装置 (ここでは loop) のパス。オプションを
        // 見てから、もとがなければ EINVAL、ブロック装置でなければ ENOTBLK。blksize= (既定 512。2 のべきで、装置の論理ブロック
        // から 4096 まで)。st_dev は装置の番号。同じ装置をもう一度マウントすると同じもの。umount で DESTROY (答えを待つ)。
        // sync と syncfs で SYNCFS (ENOSYS なら送らなくなる。読むだけのものは送らない)。FIBMAP で BMAP
        char img[320];
        snprintf(img, sizeof img, "%s/fuseblk.img", base);
        int bf = open(img, O_RDWR | O_CREAT | O_TRUNC, 0644);
        printf("ftruncate img: %s\n", err(ftruncate(bf, 1 << 20)));
        int lc = open("/dev/loop-control", O_RDWR);
        int ln = ioctl(lc, LOOP_CTL_GET_FREE);
        close(lc);
        snprintf(loop_path, sizeof loop_path, "/dev/loop%d", ln);
        int lf = open(loop_path, O_RDWR);
        printf("loop set fd: %s\n", err(ioctl(lf, LOOP_SET_FD, bf)));
        struct stat ls;
        stat(loop_path, &ls);

        fd = open("/dev/fuse", O_RDWR);
        char o2[512];
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
        printf("source a regular file: %s\n", err(mount(img, mnt, "fuseblk", 0, opts)));
        printf("source a char device: %s\n", err(mount("/dev/null", mnt, "fuseblk", 0, opts)));
        printf("source missing: %s\n", err(mount("/nonexistent-dev", mnt, "fuseblk", 0, opts)));
        printf("no source: %s\n", err(mount(NULL, mnt, "fuseblk", 0, opts)));
        snprintf(o2, sizeof o2, "%s,colour=red", opts);
        printf("unknown option, source a regular file: %s\n", err(mount(img, mnt, "fuseblk", 0, o2)));
        snprintf(o2, sizeof o2, "fd=%d,rootmode=40755,group_id=0", fd);
        printf("no user_id: %s\n", err(mount(loop_path, mnt, "fuseblk", 0, o2)));
        const char *bad_bs[] = {"1000", "256", "8192", "0", "x"};
        for (int i = 0; i < 5; i++) {
            snprintf(o2, sizeof o2, "%s,blksize=%s", opts, bad_bs[i]);
            printf("blksize=%s: %s\n", bad_bs[i], err(mount(loop_path, mnt, "fuseblk", 0, o2)));
        }
        snprintf(o2, sizeof o2, "%s,blksize=1024", opts);
        printf("mount: %s\n", err(mount(loop_path, mnt, "fuseblk", 0, o2)));
        srv = start(fd, 0, 0);
        close(fd);
        mountinfo();
        show();
        struct stat ms;
        int r = stat(mnt, &ms);
        printf("stat: %s, st_dev is the loop device: %s\n", err(r), r == 0 && ms.st_dev == ls.st_rdev ? "yes" : "no");
        pstat("stat hello", "hello");
        pstat("stat big", "big");
        show();

        // FIBMAP (CAP_SYS_RAWIO。負は EINVAL。ディレクトリは bmap がないので EINVAL で 0 を書く)
        int hf = open(at("hello"), O_RDONLY);
        int blk = 3;
        r = ioctl(hf, FIBMAP, &blk);
        printf("FIBMAP hello 3: %s, block %d\n", err(r), blk);
        blk = -1;
        r = ioctl(hf, FIBMAP, &blk);
        printf("FIBMAP hello -1: %s, block %d\n", err(r), blk);
        pid_t c = fork();
        if (c == 0) {
            if (setresuid(1000, 1000, 1000))
                _exit(1);
            int b = 3;
            int rr = ioctl(hf, FIBMAP, &b);
            printf("uid 1000: FIBMAP hello: %s, block %d\n", err(rr), b);
            _exit(0);
        }
        int st;
        waitpid(c, &st, 0);
        int df = open(mnt, O_RDONLY | O_DIRECTORY);
        blk = 1;
        r = ioctl(df, FIBMAP, &blk);
        printf("FIBMAP the root dir: %s, block %d\n", err(r), blk);
        close(df);
        show();
        sh->bmap_err = ENOSYS;
        blk = 5;
        r = ioctl(hf, FIBMAP, &blk);
        printf("FIBMAP hello 5, server answers ENOSYS: %s, block %d\n", err(r), blk);
        blk = 6;
        r = ioctl(hf, FIBMAP, &blk);
        printf("FIBMAP hello 6: %s, block %d\n", err(r), blk);
        sh->bmap_err = 0;
        close(hf);
        show();

        // SYNCFS
        int rf = open(mnt, O_RDONLY | O_DIRECTORY);
        printf("syncfs: %s\n", err(syncfs(rf)));
        show();
        sync();
        printf("sync\n");
        show();
        sh->syncfs_err = EIO;
        printf("syncfs, server answers EIO: %s\n", err(syncfs(rf)));
        sh->syncfs_err = ENOSYS;
        printf("syncfs, server answers ENOSYS: %s\n", err(syncfs(rf)));
        printf("syncfs again: %s\n", err(syncfs(rf)));
        sync();
        printf("sync\n");
        show();
        sh->syncfs_err = 0;
        close(rf);

        // 同じ装置をもう一度: 同じもの (オプションはそのまま)。読むだけにはできない (EBUSY)。外しても DESTROY は来ない
        int fd2 = open("/dev/fuse", O_RDWR);
        snprintf(o2, sizeof o2, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd2);
        printf("mount the same device again: %s\n", err(mount(loop_path, mnt2, "fuseblk", 0, o2)));
        struct stat m2;
        r = stat(mnt2, &m2);
        printf("stat it: %s, the same as the first: %s\n", err(r), r == 0 && m2.st_dev == ms.st_dev && m2.st_ino == ms.st_ino ? "yes" : "no");
        mountinfo_at(mnt2);
        printf("mount it read-only: %s\n", err(mount(loop_path, mnt2, "fuseblk", MS_RDONLY, o2)));
        printf("umount the second: %s\n", err(umount2(mnt2, 0)));
        close(fd2);
        show();

        // マウントしているあいだの LOOP_CLR_FD は AUTOCLEAR の印だけ (外して閉じたときに外れる)
        printf("loop clear fd while mounted: %s\n", err(ioctl(lf, LOOP_CLR_FD, 0)));
        struct loop_info64 li;
        r = ioctl(lf, LOOP_GET_STATUS64, &li);
        printf("loop status: %s, autoclear %s\n", err(r), r == 0 && li.lo_flags & LO_FLAGS_AUTOCLEAR ? "set" : "not set");
        close(lf);
        lf = open(loop_path, O_RDONLY);
        printf("loop status after close: %s\n", err(ioctl(lf, LOOP_GET_STATUS64, &li)));
        close(lf);
        printf("umount: %s\n", err(umount2(mnt, 0)));
        wait_server(srv);
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
        lf = open(loop_path, O_RDONLY);
        printf("loop status after umount: %s\n", err(ioctl(lf, LOOP_GET_STATUS64, &li)));
        close(lf);

        // 読むだけの装置: 読み書きのマウントは EACCES、読むだけのマウントは SYNCFS を送らない
        int rb = open(img, O_RDONLY);
        lf = open(loop_path, O_RDWR);
        printf("loop set fd read-only: %s\n", err(ioctl(lf, LOOP_SET_FD, rb)));
        fd = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
        printf("mount rw on a read-only device: %s\n", err(mount(loop_path, mnt, "fuseblk", 0, opts)));
        printf("mount ro: %s\n", err(mount(loop_path, mnt, "fuseblk", MS_RDONLY, opts)));
        srv = start(fd, 0, 0);
        close(fd);
        mountinfo();
        show();
        rf = open(mnt, O_RDONLY | O_DIRECTORY);
        printf("syncfs: %s\n", err(syncfs(rf)));
        close(rf);
        show();
        printf("umount: %s\n", err(umount2(mnt, 0)));
        wait_server(srv);
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
        printf("loop clear fd: %s\n", err(ioctl(lf, LOOP_CLR_FD, 0)));
        close(lf);
        close(rb);

        // 論理ブロックが 4096 の装置: blksize もそれから
        lf = open(loop_path, O_RDWR);
        printf("loop set fd: %s\n", err(ioctl(lf, LOOP_SET_FD, bf)));
        printf("loop block size 4096: %s\n", err(ioctl(lf, LOOP_SET_BLOCK_SIZE, 4096)));
        fd = open("/dev/fuse", O_RDWR);
        snprintf(opts, sizeof opts, "fd=%d,rootmode=40755,user_id=0,group_id=0", fd);
        printf("mount, blksize 512: %s\n", err(mount(loop_path, mnt, "fuseblk", 0, opts)));
        snprintf(o2, sizeof o2, "%s,blksize=2048", opts);
        printf("mount, blksize=2048: %s\n", err(mount(loop_path, mnt, "fuseblk", 0, o2)));
        snprintf(o2, sizeof o2, "%s,blksize=4096", opts);
        printf("mount, blksize=4096: %s\n", err(mount(loop_path, mnt, "fuseblk", 0, o2)));
        srv = start(fd, 0, 0);
        close(fd);
        mountinfo();
        pstat("stat hello", "hello");
        show();
        printf("umount: %s\n", err(umount2(mnt, 0)));
        wait_server(srv);
        __sync_synchronize();
        for (; shown < sh->n; shown++)
            printf("  srv: %s\n", sh->line[shown]);
        printf("loop clear fd: %s\n", err(ioctl(lf, LOOP_CLR_FD, 0)));
        close(lf);
        close(bf);
        unlink(img);
        *loop_path = 0;
    }
    rmdir(mnt);
    rmdir(mnt2);
    return 0;
}
