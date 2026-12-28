// FUSE (Linux の fs/fuse): ふつうのプログラム (サーバー) がファイルシステムを作る。/dev/fuse (10, 229) を開いた口を
// mount(2) の fd= にわたすと、そのマウントの下のシステムコールが要求 (fuse.h の 7.47 の形) になってサーバーに読まれ、
// サーバーが書いた答えで返る (libfuse、fuser (mcpfs)、sshfs ...)。
// - /dev/fuse の read: 要求を 1 つ (割りこみ (INTERRUPT) が先、次に FORGET)。マウントの前は EPERM、入れ物が max(8192, 80 + max_write)
//   より小さければ EINVAL、要求がなければ眠る (O_NONBLOCK なら EAGAIN)。切れたら (umount、/dev/fuse の口がみな閉じた) ENODEV
// - write: 答え 1 つ (out_header と中身)。形のまちがいは EINVAL (待っている人には EIO)、知らない unique は ENOENT、
//   unique 0 は知らせ (notify)
// - 知らせ (Linux の fs/fuse/notify.c): INVAL_INODE、INVAL_ENTRY / DELETE (名前の覚えを捨てる)、STORE (キャッシュに書く)、
//   RETRIEVE (キャッシュを NOTIFY_REPLY の要求で返す)、RESEND (答えていない要求を unique に 1<<63 をつけて送りなおす)、
//   INC_EPOCH (前に覚えた名前を使うときに捨てる)、PRUNE (使われていない名前を捨てて FORGET)、POLL (kh の口を起こす)
// - poll / select / epoll: ふつうのファイルは POLL で聞く (Handle::poll。fh と kh (開いた口の番号)、待つ人がいれば
//   SCHEDULE_NOTIFY で起こしを頼む)。ENOSYS なら二度と聞かずにいつも読み書きできる。切れたら待つ人を起こす (POLLERR)
// - INIT はマウントのときに送り (答えを待たない)、ほかの要求は INIT の答えまで待つ
// - 名前と属性は答えの entry_valid / attr_valid のあいだ覚える (0 なら毎回聞く。nodeid 0 の答えは「ない」を覚える)。
//   期限が切れたら LOOKUP で見なおし、同じ nodeid ならそのまま (Node::lookup)
// - FORGET: サーバーが名前を知らせた数 (nlookup) を inode ごとに数え、だれも持たなくなったら (名前の覚えを捨てた、
//   drop_caches の 2 ...) FORGET で返す。たまったら BATCH_FORGET にまとめ、要求が待っていても 16 回は先に読ませ、8 回
//   ゆずる (Linux の forget_batch)。根と、umount のあとは送らない
//   読んだもの (READ、READDIR、READLINK) の atime は古くなるので、次の stat は GETATTR で聞きなおす
// - READDIRPLUS: サーバーが DO_READDIRPLUS なら READDIR のかわりに。名前と属性 (entry_out) をそのまま覚え、覚えられない
//   ものはすぐ FORGET で返す (Node::readdir_fh)。READDIRPLUS_AUTO なら、はじめから読むときと、LOOKUP したか READDIRPLUS で
//   覚えた名前を使ったディレクトリだけ (Node::use_readdirplus)
// - 開く (OPEN / OPENDIR) と fh: 開いた口ごとの inode (Handle) が持ち、最後の口が閉じたら RELEASE (待たない)。close の
//   たびに FLUSH (その答えが close の答え)
// - 読む: FOPEN_DIRECT_IO なら頼まれた大きさで、ほかはページ (4096) でキャッシュ (開くとき FOPEN_KEEP_CACHE でなければ
//   捨てる。写しのページキャッシュも)。先読みは Linux の ondemand readahead (開いた口ごとのまど Ra と、印のページ
//   NodeSt::ra_mark)。posix_fadvise と readahead(2) (Handle::fadvise)、madvise の RANDOM、SEQUENTIAL、WILLNEED と実行の
//   写し (vfs::FaultRa) も見る。書く: そのまま
//   WRITE (書いたものはキャッシュにも。ページの一部だけは書きかけ (NodeSt::notup))
// - mmap: FOPEN_DIRECT_IO の MAP_SHARED は ENODEV。フォルトは read-around (Node::fault_read)、MAP_SHARED で書いたページは
//   msync / fsync / close / 外すときに FUSE_WRITE_CACHE の WRITE で書き出す (続いたページは max_pages までまとめて:
//   Node::write_cache_page)
// - allow_other がなければ、マウントした人 (user_id / group_id) のほかは EACCES。default_permissions がなければ mode を
//   見ない (サーバーが決める。access(2) と chdir は ACCESS で聞く)。許しを見る前に、覚えた属性が古ければ聞きなおす
//   (Node::permission)
// - umount で切る (Linux の fuse_kill_sb_anon: DESTROY は fuseblk だけ)。umount -f (MNT_FORCE) は外せるかを見る前に切る
// - fuseblk (mount_blk): もとはブロック装置 (loop など)。st_dev は装置の番号、blksize= がファイルシステムのブロックの
//   大きさ、同じ装置はもう一度マウントしても同じもの、umount で DESTROY (答えを待つ)、sync と syncfs で SYNCFS (INIT の
//   HAS_SYNCFS でも: /dev/fuse を CAP_SYS_ADMIN で開いたときだけ)、FIBMAP で BMAP
// - MAP_SHARED で書いたページは、sync(2) と syncfs でも書き出し (FSYNC は送らない)、書き出しのスレッド (writeback) が
//   vm.dirty_writeback_centisecs ごとに、dirty_expire_centisecs より前に書きはじめたファイルのものを書く
// - fusectl (mount -t fusectl、/sys/fs/fuse/connections): つながりごとに waiting、abort、max_background、
//   congestion_threshold (下の「fusectl」)
// - 書き戻しのキャッシュ (WRITEBACK_CACHE): write はページのキャッシュにためて、fsync、close、sync、ときどきの書き出しで
//   WRITE_CACHE の WRITE と時刻の SETATTR に。大きさと時刻はカーネルのもの
// - POSIX ACL: system.posix_acl_* は GETXATTR / SETXATTR / REMOVEXATTR。POSIX_ACL なら default_permissions にし、許しに
//   ACCESS の ACL を使う (inode ごとに覚え、属性を聞きなおすときなどに忘れる)。SETXATTR_EXT なら ACL を書く人がグループ
//   でも CAP_FSETID もなければ setxattr_flags に KILL_SGID
// aios のちがい (doc/fs.md の「FUSE」): INIT で知らせる機能は aios が受けられるものだけ (SPLICE、passthrough ...
// はなし)。INVAL_INODE と開くときに捨てるのは、写した (mmap) ページは捨てない
// - O_CREAT は CREATE で作って開く (ENOSYS なら MKNOD と OPEN: Linux の fuse_atomic_open)。作ったものの持ち主はサーバーが決める
use crate::file::{FileOps, Kind};
use crate::vfs::{self, DirEntry, Inode, InodeRef, Meta, NewNode, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use core::any::Any;
use crate::cell::RefCell;
use core::cell::Cell;

const ENOENT: i64 = 2;
const EINTR: i64 = 4;
const EIO: i64 = 5;
const ENOMEM: i64 = 12;
const EEXIST: i64 = 17;
const EAGAIN: i64 = 11;
const EACCES: i64 = 13;
const EFAULT: i64 = 14;
const ENODEV: i64 = 19;
const ENOTTY: i64 = 25;
const ENAMETOOLONG: i64 = 36;
const ENOSYS: i64 = 38;
// renameat2 と RENAME2 の印
const RENAME_NOREPLACE: u32 = 1;
const RENAME_EXCHANGE: u32 = 2;
const RENAME_WHITEOUT: u32 = 4;
const EOPNOTSUPP: i64 = 95;
const ECONNABORTED: i64 = 103;
const ENOTCONN: i64 = 107;
const ECONNREFUSED: i64 = 111;
const EPERM: i64 = 1;
const E2BIG: i64 = 7;
const ENODATA: i64 = 61;

/// /dev/fuse (Linux の misc の FUSE_MINOR)
const MAJOR: u32 = 10;
const MINOR: u32 = 229;
const SUPER_MAGIC: u64 = 0x6573_5546;
const ROOT_ID: u64 = 1;
const KERNEL_VERSION: u32 = 7;
const KERNEL_MINOR: u32 = 47;
const MIN_READ_BUFFER: usize = 8192;
const IN_HEADER: usize = 40;
const OUT_HEADER: usize = 16;
const WRITE_IN: usize = 40;
const PAGE: usize = 4096;
/// 1 つの要求で運ぶページの数 (Linux の FUSE_DEFAULT_MAX_PAGES_PER_REQ) と、INIT の max_pages の上限 (fuse_max_pages_limit)
const DEFAULT_MAX_PAGES: u32 = 32;
/// INIT で決まらなければ (Linux の FUSE_DEFAULT_MAX_BACKGROUND。congestion_threshold はその 3/4)
const DEFAULT_MAX_BACKGROUND: u32 = 12;
const MAX_PAGES_LIMIT: u32 = 256;
/// 先読み (Linux の bdi の ra_pages: VM_READAHEAD_PAGES。INIT の答えの max_readahead がもっと小さければそれに)
const READAHEAD: usize = 128 * 1024;
/// 写したところのフォルトでキャッシュになかった数がこれより多くなったら read-around しない (Linux の MMAP_LOTSAMISS)
const MMAP_LOTSAMISS: u16 = 100;
/// 名前の長さの上限 (Linux の FUSE_NAME_MAX: READDIR の答え)。LOOKUP と知らせは、はじめ NAME_LOW_MAX で、INIT で
/// MAX_PAGES の max_pages が 2 より多ければ NAME_MAX (Linux の fc->name_max)
const NAME_MAX: usize = 4095;
const NAME_LOW_MAX: usize = 1024;
/// 知らせの位置の上限 (Linux の MAX_LFS_FILESIZE)
const MAX_LFS_FILESIZE: u64 = i64::MAX as u64;

// 要求 (opcode)
const LOOKUP: u32 = 1;
const FORGET: u32 = 2;
const GETATTR: u32 = 3;
const SETATTR: u32 = 4;
const READLINK: u32 = 5;
const SYMLINK: u32 = 6;
const MKNOD: u32 = 8;
const MKDIR: u32 = 9;
const UNLINK: u32 = 10;
const RMDIR: u32 = 11;
const RENAME: u32 = 12;
const LINK: u32 = 13;
const OPEN: u32 = 14;
const READ: u32 = 15;
const WRITE: u32 = 16;
const STATFS: u32 = 17;
const RELEASE: u32 = 18;
const FSYNC: u32 = 20;
/// WRITE の write_flags: ページのキャッシュ (写し) からの書き出し (Linux の FUSE_WRITE_CACHE)
const WRITE_CACHE: u32 = 1;
/// FSYNC の fsync_flags: fdatasync (Linux の FUSE_FSYNC_FDATASYNC)
const FSYNC_FDATASYNC: u32 = 1;
const SETXATTR: u32 = 21;
const GETXATTR: u32 = 22;
const LISTXATTR: u32 = 23;
const REMOVEXATTR: u32 = 24;
const FLUSH: u32 = 25;
const INIT: u32 = 26;
const OPENDIR: u32 = 27;
const READDIR: u32 = 28;
const RELEASEDIR: u32 = 29;
const ACCESS: u32 = 34;
const CREATE: u32 = 35;
const INTERRUPT: u32 = 36;
const BMAP: u32 = 37;
const DESTROY: u32 = 38;
const IOCTL: u32 = 39;
const POLL: u32 = 40;
/// RETRIEVE の答え (unique はサーバーが決めたもの。答えはない)
const NOTIFY_REPLY: u32 = 41;
const BATCH_FORGET: u32 = 42;
const READDIRPLUS: u32 = 44;
const RENAME2: u32 = 45;
const SYNCFS: u32 = 50;

// INIT の機能の印
const ASYNC_READ: u64 = 1 << 0;
const BIG_WRITES: u64 = 1 << 5;
const HAS_IOCTL_DIR: u64 = 1 << 11;
const DO_READDIRPLUS: u64 = 1 << 13;
const READDIRPLUS_AUTO: u64 = 1 << 14;
const WRITEBACK_CACHE: u64 = 1 << 16;
const NO_OPEN_SUPPORT: u64 = 1 << 17;
const PARALLEL_DIROPS: u64 = 1 << 18;
const MAX_PAGES: u64 = 1 << 22;
const POSIX_ACL: u64 = 1 << 20;
const NO_OPENDIR_SUPPORT: u64 = 1 << 24;
/// SETXATTR の要求に setxattr_flags (ACL を書くときの KILL_SGID) をつける (7.33)
const SETXATTR_EXT: u64 = 1 << 29;
/// setxattr_flags: ACL を書くときに setgid を落とす
const SETXATTR_ACL_KILL_SGID: u32 = 1 << 0;
const INIT_EXT: u64 = 1 << 30;
/// sync と syncfs を SYNCFS で (7.47。/dev/fuse を CAP_SYS_ADMIN で開いたつながりだけに知らせ、受ける)
const HAS_SYNCFS: u64 = 1 << 44;
/// aios が受けられる機能 (Linux 7.4 の fuse_new_init はもっと多い: SPLICE、HANDLE_KILLPRIV ...)
const INIT_FLAGS: u64 = ASYNC_READ
    | BIG_WRITES
    | HAS_IOCTL_DIR
    | DO_READDIRPLUS
    | READDIRPLUS_AUTO
    | WRITEBACK_CACHE
    | NO_OPEN_SUPPORT
    | PARALLEL_DIROPS
    | POSIX_ACL
    | MAX_PAGES
    | NO_OPENDIR_SUPPORT
    | SETXATTR_EXT
    | INIT_EXT;

// OPEN の答えの印
const FOPEN_DIRECT_IO: u32 = 1 << 0;
const FOPEN_KEEP_CACHE: u32 = 1 << 1;
const FOPEN_NOFLUSH: u32 = 1 << 5;

// SETATTR の valid
const FATTR_MODE: u32 = 1 << 0;
const FATTR_UID: u32 = 1 << 1;
const FATTR_GID: u32 = 1 << 2;
const FATTR_SIZE: u32 = 1 << 3;
const FATTR_ATIME: u32 = 1 << 4;
const FATTR_MTIME: u32 = 1 << 5;
const FATTR_FH: u32 = 1 << 6;
const FATTR_LOCKOWNER: u32 = 1 << 9;
const FATTR_CTIME: u32 = 1 << 10;
/// 書き戻しのキャッシュで、1 つのファイルの汚れたページがこれだけになったら書き出す (Linux の balance_dirty_pages)
const DIRTY_MAX: usize = 1024;

const IOCTL_RETRY: u32 = 1 << 2;
const IOCTL_DIR: u32 = 1 << 4;
const GETATTR_FH: u32 = 1 << 0;
/// INTERRUPT の unique の印 (要求の unique はいつも偶数)
const INT_REQ_BIT: u64 = 1;
/// 知らせ RESEND で送りなおした要求の unique の印
const UNIQUE_RESEND: u64 = 1 << 63;

// サーバーが「ない」と答えたもの (ENOSYS: 二度と聞かない。Linux の fc->no_*)
const NO_OPEN: u32 = 1 << 0;
const NO_OPENDIR: u32 = 1 << 1;
const NO_FLUSH: u32 = 1 << 2;
const NO_ACCESS: u32 = 1 << 3;
const NO_GETXATTR: u32 = 1 << 4;
const NO_SETXATTR: u32 = 1 << 5;
const NO_LISTXATTR: u32 = 1 << 6;
const NO_REMOVEXATTR: u32 = 1 << 7;
const NO_INTERRUPT: u32 = 1 << 8;
const NO_FSYNC: u32 = 1 << 9;
const NO_CREATE: u32 = 1 << 10;
const NO_POLL: u32 = 1 << 11;

// open の印
const O_LARGEFILE: u32 = crate::arch::abi::O_LARGEFILE;
const O_CREAT: u32 = 0o100;
const O_EXCL: u32 = 0o200;
const O_NOCTTY: u32 = 0o400;
const O_TRUNC: u32 = 0o1000;
const O_CLOEXEC: u32 = 0o2000000;

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn put32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

fn put64(v: &mut Vec<u8>, x: u64) {
    v.extend_from_slice(&x.to_le_bytes());
}

/// 名前を 0 で終わる形に
fn cname(name: &str) -> Vec<u8> {
    let mut v = Vec::with_capacity(name.len() + 1);
    v.extend_from_slice(name.as_bytes());
    v.push(0);
    v
}

fn now() -> u64 {
    crate::timer::uptime_ns()
}

/// 答えの有効な時間 (秒と ns) の期限 (起動からの ns)。0 秒は覚えない (Linux の fuse_time_to_jiffies)
fn until(sec: u64, nsec: u32) -> u64 {
    if sec == 0 && nsec == 0 {
        return 0;
    }
    now().saturating_add(sec.saturating_mul(1_000_000_000)).saturating_add(nsec.min(999_999_999) as u64)
}

fn fresh(t: u64) -> bool {
    t != 0 && now() < t
}

/// 開いてよい種類 (Linux の fuse_valid_type)
fn valid_type(m: u32) -> bool {
    matches!(m & S_IFMT, vfs::S_IFREG | vfs::S_IFDIR | vfs::S_IFLNK | vfs::S_IFCHR | vfs::S_IFBLK | vfs::S_IFIFO | vfs::S_IFSOCK)
}

/// 答えの属性 (struct fuse_attr、88 バイト) がおかしい (Linux の fuse_invalid_attr)
fn invalid_attr(a: &[u8]) -> bool {
    !valid_type(u32_at(a, 60)) || u64_at(a, 8) > i64::MAX as u64
}

/// struct fuse_attr から Meta (種類 ty は inode を作ったときのまま: Linux の fuse_change_attributes)
fn attr_meta(a: &[u8], ty: u32) -> Meta {
    let t = |s: usize, n: usize| u64_at(a, s).saturating_mul(1_000_000_000).saturating_add(u32_at(a, n).min(999_999_999) as u64);
    Meta {
        ino: u64_at(a, 0),
        size: u64_at(a, 8),
        blocks: u64_at(a, 16),
        atime: t(24, 48),
        mtime: t(32, 52),
        ctime: t(40, 56),
        mode: ty | (u32_at(a, 60) & 0o7777),
        nlink: u32_at(a, 64),
        uid: u32_at(a, 68),
        gid: u32_at(a, 72),
        rdev: u32_at(a, 76) as u64,
        btime: None,
    }
}

/// setattr_in の時刻 (秒を s、ナノ秒を n のところに)
fn put_time(a: &mut [u8], s: usize, n: usize, ns: u64) {
    a[s..s + 8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
    a[n..n + 4].copy_from_slice(&((ns % 1_000_000_000) as u32).to_le_bytes());
}

// ---- 要求とつながり ----

const PENDING: u8 = 0;
const SENT: u8 = 1;
const DONE: u8 = 2;

/// SIGKILL を受けた人が、サーバーがもう読んだ要求の答えを待つ時間 (tick。SIGKILL からか、サーバーが最後に答えてから: 口がいくつあっても、
/// 閉じるときの FLUSH で何度も待たない)。aios がえらんだちがい (fuse-killed-wait): Linux は答えまでずっと待つので、答えないサーバーが
/// 1 つあると、消せないプロセスと、終わらない PID の namespace (コンテナ) がのこる。待つ人が /dev/fuse の口を自分でも持っていれば、
/// サーバーが死んでもつながりは切れない
const KILLED_WAIT: u64 = 5 * crate::timer::HZ;

/// だれの名前で送るか
#[derive(Clone, Copy, PartialEq)]
enum How {
    /// INIT の答えを待ち、呼んだ人の fsuid / fsgid / pid をつける
    Normal,
    /// 待たない (Linux の args.force: FLUSH)
    Force,
    /// 待たず、だれでもない (uid、gid、pid が 0。Linux の nocreds: INIT、RELEASE)
    NoCreds,
    /// 書き出しのスレッドとして (uid と gid は 0、pid はそのスレッド: Linux の sync(2) と syncfs の write_inode は
    /// flusher の kworker が送る)。待ち方は Normal と同じ
    Flusher,
}

struct Req {
    /// RESEND で UNIQUE_RESEND がつく (msg の頭のものも)
    unique: Cell<u64>,
    msg: RefCell<Vec<u8>>,
    /// 答えの中身の大きさ (argvar なら、それより短くてよい: Linux の out_argvar)
    out: usize,
    argvar: bool,
    state: Cell<u8>,
    /// 待っている人がシグナルを受けた (読まれたら INTERRUPT を)
    interrupted: Cell<bool>,
    /// 待つ人が SIGKILL で手放した。答えが来たら late で片づける
    left: Cell<bool>,
    answer: RefCell<Option<Result<Vec<u8>, i64>>>,
    /// 待つ人のいない要求 (INIT、RELEASE): 答えたら (切れても) 呼ぶ
    end: End,
    /// fusectl の waiting に数える (Linux の FR_WAITING: FORGET のほかはみな。INIT と RELEASE も)
    _waiting: Waiting,
}

/// 終わっていない要求の数え (Linux の num_waiting: fusectl の waiting。INIT の答えを待つあいだも)。落とすと減る
struct Waiting(Rc<Cell<u64>>);

impl Waiting {
    fn new(c: &Rc<Cell<u64>>) -> Self {
        c.set(c.get() + 1);
        Waiting(c.clone())
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

/// 待つ人のいない要求の終わりに呼ぶもの
type End = Option<fn(&Rc<Conn>, Result<Vec<u8>, i64>)>;

impl Req {
    fn set_unique(&self, u: u64) {
        self.unique.set(u);
        self.msg.borrow_mut()[8..16].copy_from_slice(&u.to_le_bytes());
    }
}

fn req_chan(r: &Rc<Req>) -> usize {
    Rc::as_ptr(r) as usize
}

/// 1 つのつながり (Linux の fuse_conn と fuse_chan: マウントと /dev/fuse の口が分けあう)
pub struct Conn {
    /// ファイルシステムの番号 (InodeRef::id の .0)
    fs: usize,
    st: RefCell<St>,
    /// 終わっていない要求の数 (Waiting)
    waiting: Rc<Cell<u64>>,
    /// サーバーが最後に答えたとき (tick。KILLED_WAIT)
    answered: Cell<u64>,
}

struct St {
    connected: bool,
    initialized: bool,
    /// INIT がうまくいかなかった (ECONNREFUSED)
    conn_error: bool,
    max_write: u32,
    max_read: u32,
    max_pages: u32,
    /// 先読みのまどの大きさ (ページ。Linux の bdi の ra_pages)
    ra_pages: u32,
    user_id: u32,
    group_id: u32,
    allow_other: bool,
    default_permissions: bool,
    ioctl_dir: bool,
    no: u32,
    reqctr: u64,
    pending: VecDeque<Rc<Req>>,
    processing: BTreeMap<u64, Rc<Req>>,
    interrupts: VecDeque<Rc<Req>>,
    /// 忘れてよい inode (nodeid と、LOOKUP などで知らせた数 nlookup)。答えのいらない FORGET / BATCH_FORGET で送る
    forgets: VecDeque<(u64, u64)>,
    /// 要求が待っていても FORGET を先に読ませる残り (Linux の fiq->forget_batch: 16 回先にし、8 回ゆずる)
    forget_batch: i32,
    /// マウントされている (Linux の SB_ACTIVE)。umount のあとは inode を忘れても FORGET を送らない
    active: bool,
    /// サーバーの答えた fuse.h の版の小さいほう (16 より前は BATCH_FORGET がない)
    minor: u32,
    /// READDIR のかわりに READDIRPLUS (Linux の do_readdirplus)。auto なら、はじめから読むときと、すすめられたときだけ
    rdplus: bool,
    rdplus_auto: bool,
    /// INIT の WRITEBACK_CACHE: 書いたものをページのキャッシュにためて、あとで書き出す (Linux の fc->writeback_cache)
    writeback_cache: bool,
    /// INIT の POSIX_ACL: default_permissions になり、許しを ACL でも見る (Linux の fc->posix_acl)
    posix_acl: bool,
    /// INIT の SETXATTR_EXT: SETXATTR の頭が 16 バイト (Linux の fc->setxattr_ext)
    setxattr_ext: bool,
    nodes: BTreeMap<u64, Weak<Node>>,
    root: Weak<Node>,
    /// /dev/fuse の開いた口の数 (0 になったら切る)
    devs: usize,
    /// 状態が変わるたびに増える (epoll の EPOLLET)
    generation: u64,
    /// 名前の覚えの世代 (サーバーの INC_EPOCH で増える。前の世代の覚えは見なおさずに捨てる: Linux の fc->epoch)
    epoch: u64,
    /// LOOKUP と知らせの名前の長さの上限 (Linux の fc->name_max)
    name_max: usize,
    /// 開いた口の番号 (poll の kh: Linux の fc->khctr)
    khctr: u64,
    /// poll で起こしを頼んだ口 (kh から: Linux の fc->polled_files)
    polled: BTreeMap<u64, Weak<PollWait>>,
    /// INIT で決まる上限 (fusectl の max_background と congestion_threshold。aios は使わない)
    max_background: u32,
    congestion: u32,
    /// fusectl にある (マウントから umount まで: Linux の fuse_ctl_add_conn と fuse_ctl_remove_conn)。マウントした時
    ctl: bool,
    born: u64,
    /// fuseblk のもとのブロック装置 ((major, minor) と開いた口。umount まで持つ: Linux の sb->s_bdev_file)
    bdev: Option<((u32, u32), Kind)>,
    /// ファイルシステムのブロックの大きさ (fuse は 4096、fuseblk は blksize=: Linux の s_blocksize)
    blksize: u32,
    /// sync と syncfs を SYNCFS で知らせる (fuseblk と、INIT の HAS_SYNCFS: Linux の fc->sync_fs。ENOSYS でやめる)
    sync_fs: bool,
    /// /dev/fuse を CAP_SYS_ADMIN で開いた (HAS_SYNCFS を知らせて受ける: Linux の fc->syncfs_capable)
    syncfs_capable: bool,
    /// BMAP が ENOSYS だった (Linux の fc->no_bmap)
    no_bmap: bool,
    /// RENAME2 が ENOSYS だった (Linux の fc->no_rename2)
    no_rename2: bool,
}

impl Drop for Conn {
    fn drop(&mut self) {
        vfs::fs_gone(self.fs);
    }
}

impl Conn {
    /// /dev/fuse を読む人が眠るところ
    fn chan(&self) -> usize {
        self as *const Conn as usize
    }

    /// INIT の答えを待つ人が眠るところ
    fn init_chan(&self) -> usize {
        self.chan() + 1
    }

    fn kick(&self) {
        self.st.borrow_mut().generation += 1;
        crate::proc::wakeup(self.chan());
        crate::proc::poll_wake(self.chan());
    }

    fn limits(&self) -> (usize, usize, usize) {
        let st = self.st.borrow();
        (st.max_read as usize, st.max_write as usize, st.max_pages as usize)
    }

    fn ra_pages(&self) -> u64 {
        self.st.borrow().ra_pages as u64
    }

    fn wb(&self) -> bool {
        self.st.borrow().writeback_cache
    }

    fn has(&self, no: u32) -> bool {
        self.st.borrow().no & no == 0
    }

    fn set_no(&self, no: u32) {
        self.st.borrow_mut().no |= no;
    }

    /// いまのプロセスが使ってよいか (Linux の fuse_allow_current_process: allow_other がなければ、uid と gid が
    /// みな user_id / group_id の人だけ)
    fn allowed(&self) -> bool {
        let st = self.st.borrow();
        if st.allow_other {
            return true;
        }
        let c = crate::cred::current();
        let (u, g) = (st.user_id, st.group_id);
        c.euid == u && c.suid == u && c.uid == u && c.egid == g && c.sgid == g && c.gid == g
    }

    fn root(&self) -> Option<Rc<Node>> {
        self.st.borrow().root.upgrade()
    }

    /// 要求を作る (まだ並べない)。Normal は INIT の答えまで待つ (Linux の fuse_get_req: SIGKILL でだけ起きる)
    #[allow(clippy::too_many_arguments)]
    fn make(&self, op: u32, nodeid: u64, args: &[&[u8]], out: usize, argvar: bool, how: How, end: End) -> Result<Rc<Req>, i64> {
        let normal = matches!(how, How::Normal | How::Flusher);
        let _w = normal.then(|| Waiting::new(&self.waiting));
        if normal {
            loop {
                {
                    let st = self.st.borrow();
                    if st.initialized || !st.connected {
                        if !st.connected {
                            return Err(-ENOTCONN);
                        }
                        if st.conn_error {
                            return Err(-ECONNREFUSED);
                        }
                        break;
                    }
                }
                crate::proc::sleep_killable(self.init_chan())?;
            }
        } else if !self.st.borrow().connected {
            return Err(-ENOTCONN);
        }
        let unique = {
            let mut st = self.st.borrow_mut();
            st.reqctr += 2;
            st.reqctr
        };
        Ok(self.build(op, unique, nodeid, args, out, argvar, how, end))
    }

    /// 要求の形を作る
    #[allow(clippy::too_many_arguments)]
    fn build(&self, op: u32, unique: u64, nodeid: u64, args: &[&[u8]], out: usize, argvar: bool, how: How, end: End) -> Rc<Req> {
        let len = IN_HEADER + args.iter().map(|a| a.len()).sum::<usize>();
        let (uid, gid, pid) = match how {
            How::NoCreds => (0, 0, 0),
            How::Flusher => (0, 0, WRITEBACK.get().pid),
            _ => {
                let c = crate::cred::current();
                (c.fsuid, c.fsgid, crate::proc::current().pid)
            }
        };
        let mut msg = Vec::with_capacity(len);
        put32(&mut msg, len as u32);
        put32(&mut msg, op);
        put64(&mut msg, unique);
        put64(&mut msg, nodeid);
        put32(&mut msg, uid);
        put32(&mut msg, gid);
        put32(&mut msg, pid);
        put32(&mut msg, 0);
        for a in args {
            msg.extend_from_slice(a);
        }
        Rc::new(Req {
            unique: Cell::new(unique),
            msg: RefCell::new(msg),
            out,
            argvar,
            state: Cell::new(PENDING),
            interrupted: Cell::new(false),
            left: Cell::new(false),
            answer: RefCell::new(None),
            end,
            _waiting: Waiting::new(&self.waiting),
        })
    }

    /// RETRIEVE の答え (Linux の fuse_simple_notify_reply): サーバーが決めた unique の NOTIFY_REPLY を、書いた人の名前で
    /// 並べる (答えはない。読まれたら終わり)
    fn notify_reply(&self, unique: u64, nodeid: u64, args: &[&[u8]]) -> Result<(), i64> {
        if !self.st.borrow().connected {
            return Err(-ENOTCONN);
        }
        self.queue(self.build(NOTIFY_REPLY, unique, nodeid, args, 0, false, How::Force, Some(ignore_end)));
        Ok(())
    }

    /// 答えていない要求を送りなおす (Linux の fuse_chan_resend: 知らせ RESEND)。読まれた要求をみな、unique に
    /// UNIQUE_RESEND をつけて待つ列の頭へ (古いものから)。割りこみの列からは外す (読まれたら、また並ぶ)
    fn resend(&self) {
        {
            let mut st = self.st.borrow_mut();
            if !st.connected {
                return;
            }
            let reqs: Vec<Rc<Req>> = core::mem::take(&mut st.processing).into_values().collect();
            for r in reqs.iter().rev() {
                r.state.set(PENDING);
                r.set_unique(r.unique.get() | UNIQUE_RESEND);
                st.interrupts.retain(|q| !Rc::ptr_eq(q, r));
                st.pending.push_front(r.clone());
            }
        }
        self.kick();
    }

    fn epoch(&self) -> u64 {
        self.st.borrow().epoch
    }

    fn name_max(&self) -> usize {
        self.st.borrow().name_max
    }

    /// 知らせ PRUNE の 1 つ (Linux の fuse_try_prune_one_inode と d_prune_aliases): その inode をさす名前の覚えを、ほかに
    /// だれも持っていなくて (開いた口、cwd ...)、下に覚えた名前もなければ捨てる (inode も捨てて FORGET)
    fn prune_node(&self, nodeid: u64) {
        let Some(t) = self.node(nodeid) else { return };
        let dirs: Vec<Rc<Node>> = self.st.borrow().nodes.values().filter_map(|w| w.upgrade()).filter(|d| !Rc::ptr_eq(d, &t)).collect();
        let points = |e: &(Option<Rc<Node>>, u64, u64)| e.0.as_ref().is_some_and(|n| Rc::ptr_eq(n, &t));
        let refs: usize = dirs.iter().map(|d| d.st.borrow().entries.values().filter(|e| points(e)).count()).sum();
        if refs == 0 || Rc::strong_count(&t) != refs + 1 || !t.st.borrow().entries.is_empty() {
            return;
        }
        let mut gone = Vec::new();
        for d in &dirs {
            let mut st = d.st.borrow_mut();
            let names: Vec<String> = st.entries.iter().filter(|(_, e)| points(e)).map(|(k, _)| k.clone()).collect();
            gone.extend(names.iter().filter_map(|k| st.entries.remove(k)));
        }
        drop(dirs);
        drop(gone);
    }

    fn queue(&self, r: Rc<Req>) {
        self.st.borrow_mut().pending.push_back(r);
        self.kick();
    }

    /// 要求を送って答えを待つ (Linux の fuse_simple_request と request_wait_answer)
    fn request(&self, op: u32, nodeid: u64, args: &[&[u8]], out: usize, argvar: bool, how: How) -> Result<Vec<u8>, i64> {
        let r = self.make(op, nodeid, args, out, argvar, how, None)?;
        self.queue(r.clone());
        self.wait(&r, !matches!(how, How::Normal | How::Flusher))
    }

    /// 答えを待つ: どのシグナルでも起き、サーバーが読んだあとなら INTERRUPT を送る。それからは SIGKILL でだけ起き、
    /// まだ読まれていなければ取りさげて EINTR。読まれていれば (force の要求も) 答えまで、SIGKILL されていれば KILLED_WAIT のあいだ待つ
    fn wait(&self, r: &Rc<Req>, force: bool) -> Result<Vec<u8>, i64> {
        let chan = req_chan(r);
        let done = || r.state.get() == DONE;
        if self.has(NO_INTERRUPT) {
            while !done() {
                if crate::proc::sleep(chan).is_err() {
                    r.interrupted.set(true);
                    if r.state.get() == SENT {
                        self.queue_interrupt(r);
                    }
                    break;
                }
            }
        }
        if !force {
            while !done() {
                if crate::proc::sleep_killable(chan).is_err() {
                    if r.state.get() == PENDING {
                        // (サーバーに写しているとちゅうなら、どの列にもいなくて、このあと読まれたことになる)
                        r.left.set(true);
                        self.st.borrow_mut().pending.retain(|q| !Rc::ptr_eq(q, r));
                        return Err(-EINTR);
                    }
                    break;
                }
            }
        }
        while !done() {
            if crate::proc::sleep_killable(chan).is_ok() {
                continue;
            }
            let until = self.answered.get().max(crate::proc::current().killed_at) + KILLED_WAIT;
            if crate::timer::ticks() < until {
                crate::proc::sleep_nointr_until(chan, until);
            } else {
                r.left.set(true);
                self.st.borrow_mut().pending.retain(|q| !Rc::ptr_eq(q, r));
                return Err(-EINTR);
            }
        }
        r.answer.borrow_mut().take().unwrap_or(Err(-EIO))
    }

    fn queue_interrupt(&self, r: &Rc<Req>) {
        {
            let mut st = self.st.borrow_mut();
            if st.interrupts.iter().any(|q| Rc::ptr_eq(q, r)) {
                return;
            }
            st.interrupts.push_back(r.clone());
        }
        self.kick();
    }

    /// 待つ人が手放した要求 (left) に、遅れて来た答え: もらった inode は FORGET で、開いた口は RELEASE で返す
    fn late(self: &Rc<Self>, r: &Req, a: Result<Vec<u8>, i64>) {
        let Ok(o) = a else { return };
        let (op, nodeid, flags) = {
            let m = r.msg.borrow();
            (u32_at(&m, 4), u64_at(&m, 16), if m.len() >= IN_HEADER + 4 { u32_at(&m, IN_HEADER) } else { 0 })
        };
        let release = |op: u32, nodeid: u64, fh: u64| {
            let mut a = Vec::with_capacity(24);
            put64(&mut a, fh);
            put32(&mut a, flags);
            a.resize(24, 0);
            if let Ok(r) = self.make(op, nodeid, &[&a], 0, false, How::NoCreds, Some(ignore_end)) {
                self.queue(r);
            }
        };
        let forget = |p: usize| {
            if u64_at(&o, p) != 0 {
                self.queue_forget(u64_at(&o, p), 1);
            }
        };
        match op {
            OPEN if o.len() >= 8 => release(RELEASE, nodeid, u64_at(&o, 0)),
            OPENDIR if o.len() >= 8 => release(RELEASEDIR, nodeid, u64_at(&o, 0)),
            CREATE if o.len() >= 136 => {
                release(RELEASE, u64_at(&o, 0), u64_at(&o, 128));
                forget(0);
            }
            LOOKUP | SYMLINK | MKNOD | MKDIR | LINK if o.len() >= 128 => forget(0),
            READDIRPLUS => {
                let mut p = 0;
                while p + 152 <= o.len() {
                    let nl = u32_at(&o, p + 144) as usize;
                    // . と .. は、数に入れない
                    if nl > NAME_MAX || p + 152 + nl > o.len() || nl == 0 {
                        break;
                    }
                    if !matches!(&o[p + 152..p + 152 + nl], b"." | b"..") {
                        forget(p);
                    }
                    p += (152 + nl + 7) & !7;
                }
            }
            _ => {}
        }
    }

    /// inode を忘れたことを知らせる (Linux の fuse_chan_queue_forget: 切れていれば何もしない)
    fn queue_forget(&self, nodeid: u64, nlookup: u64) {
        {
            let mut st = self.st.borrow_mut();
            if !st.connected || !st.active {
                return;
            }
            st.forgets.push_back((nodeid, nlookup));
        }
        self.kick();
    }

    /// 要求を終える (答えた、切れた)
    fn finish(self: &Rc<Self>, r: &Rc<Req>, a: Result<Vec<u8>, i64>) {
        r.state.set(DONE);
        self.st.borrow_mut().interrupts.retain(|q| !Rc::ptr_eq(q, r));
        match r.end {
            Some(f) => f(self, a),
            None if r.left.get() => self.late(r, a),
            None => {
                *r.answer.borrow_mut() = Some(a);
                crate::proc::wakeup(req_chan(r));
            }
        }
    }

    /// つながりを切る (Linux の fuse_abort_conn: umount、/dev/fuse の口がみな閉じた)。待っている要求は ECONNABORTED、
    /// これからの要求は ENOTCONN、/dev/fuse の read は ENODEV
    fn abort(self: &Rc<Self>) {
        let reqs = {
            let mut st = self.st.borrow_mut();
            if !st.connected {
                return;
            }
            st.connected = false;
            st.initialized = true;
            st.interrupts.clear();
            st.forgets.clear();
            let mut v: Vec<Rc<Req>> = core::mem::take(&mut st.processing).into_values().collect();
            v.extend(st.pending.drain(..));
            v
        };
        // poll で待つ人を起こす (聞きなおすと ENOTCONN で POLLERR: Linux の fuse_end_polls)
        self.wake_polls(None);
        for r in reqs {
            self.finish(&r, Err(-ECONNABORTED));
        }
        crate::proc::wakeup(self.init_chan());
        self.kick();
    }

    /// 開く口の番号 (Linux の fuse_file_alloc の kh。OPEN / OPENDIR / CREATE を送る前に、しくじっても増える)
    fn next_kh(&self) -> u64 {
        let mut st = self.st.borrow_mut();
        st.khctr += 1;
        st.khctr
    }

    /// poll で起こしを頼んだ口を起こす (kh が None ならみな。Linux の fuse_notify_poll_wakeup と fuse_end_polls)
    fn wake_polls(&self, kh: Option<u64>) {
        let ws: Vec<Rc<PollWait>> = {
            let st = self.st.borrow();
            match kh {
                Some(k) => st.polled.get(&k).and_then(|w| w.upgrade()).into_iter().collect(),
                None => st.polled.values().filter_map(|w| w.upgrade()).collect(),
            }
        };
        for w in ws {
            w.wakes.set(w.wakes.get() + 1);
            crate::proc::poll_wake(Rc::as_ptr(&w) as usize);
        }
    }

    /// nodeid の inode (あれば属性を新しく。種類が変わっていれば作りなおす: Linux の fuse_iget)。サーバーが知らせた
    /// 数 (nlookup) を 1 つ足す
    fn iget(self: &Rc<Self>, nodeid: u64, attr: &[u8], valid: u64, nsec: u32) -> Rc<Node> {
        let ty = u32_at(attr, 60) & S_IFMT;
        let old = self.st.borrow().nodes.get(&nodeid).and_then(|w| w.upgrade());
        let n = match old {
            Some(n) if n.st.borrow().meta.mode & S_IFMT == ty => n,
            old => {
                // 種類の変わった、前のもの: これからは表にないので、名前の覚えはここで捨てる (輪になっていると、umount のときに見つからない)
                let names = old.map(|o| core::mem::take(&mut o.st.borrow_mut().entries));
                drop(names);
                Node::new(self, nodeid, Meta { mode: ty, ..Meta::default() })
            }
        };
        n.set_attr(attr, valid, nsec);
        n.nlookup.set(n.nlookup.get() + 1);
        n
    }

    fn node(&self, nodeid: u64) -> Option<Rc<Node>> {
        self.st.borrow().nodes.get(&nodeid).and_then(|w| w.upgrade())
    }
}

/// INIT (マウントのときに。答えを待たない: Linux の fuse_send_init)
fn send_init(conn: &Rc<Conn>) {
    let mut a = Vec::with_capacity(64);
    put32(&mut a, KERNEL_VERSION);
    put32(&mut a, KERNEL_MINOR);
    put32(&mut a, READAHEAD as u32);
    let flags = INIT_FLAGS | if conn.st.borrow().syncfs_capable { HAS_SYNCFS } else { 0 };
    put32(&mut a, flags as u32);
    put32(&mut a, (flags >> 32) as u32);
    a.resize(64, 0);
    if let Ok(r) = conn.make(INIT, 0, &[&a], 64, true, How::NoCreds, Some(init_end)) {
        conn.queue(r);
    }
}

/// INIT の答え (Linux の process_init_reply)
fn init_end(conn: &Rc<Conn>, r: Result<Vec<u8>, i64>) {
    {
        let mut st = conn.st.borrow_mut();
        match r {
            Ok(mut o) if o.len() >= 8 && u32_at(&o, 0) == KERNEL_VERSION => {
                o.resize(64, 0);
                let minor = u32_at(&o, 4);
                st.minor = minor.min(KERNEL_MINOR);
                let mut flags = u32_at(&o, 12) as u64;
                if flags & INIT_EXT != 0 {
                    flags |= (u32_at(&o, 32) as u64) << 32;
                }
                if minor >= 6 {
                    st.ioctl_dir = flags & HAS_IOCTL_DIR != 0;
                    st.rdplus = flags & DO_READDIRPLUS != 0;
                    st.rdplus_auto = st.rdplus && flags & READDIRPLUS_AUTO != 0;
                    st.writeback_cache = flags & WRITEBACK_CACHE != 0;
                    st.setxattr_ext = flags & SETXATTR_EXT != 0;
                    if flags & HAS_SYNCFS != 0 && st.syncfs_capable {
                        st.sync_fs = true;
                    }
                    if flags & POSIX_ACL != 0 {
                        st.default_permissions = true;
                        st.posix_acl = true;
                    }
                    if flags & MAX_PAGES != 0 {
                        st.max_pages = MAX_PAGES_LIMIT.min((u16::from_le_bytes([o[28], o[29]]) as u32).max(1));
                        // PATH_MAX の名前は 2 ページいることがある (rename)
                        if st.max_pages > 1 {
                            st.name_max = NAME_MAX;
                        }
                    }
                }
                st.max_write = if minor < 5 { 4096 } else { u32_at(&o, 20).max(4096) };
                // 先読みは max_readahead (6 より前は max_read) までに
                let ra = if minor >= 6 { u32_at(&o, 8) } else { st.max_read } / PAGE as u32;
                st.ra_pages = st.ra_pages.min(ra);
                // max_background と congestion_threshold (0 は変えない。CAP_SYS_ADMIN のないサーバーは
                // max_user_bgreq / max_user_congthresh まで: Linux の process_init_limits)
                if minor >= 13 {
                    let admin = crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN);
                    let lim = |v: u16| if admin { v as u32 } else { (v as u32).min(user_limit()) };
                    let (bg, cg) = (u16::from_le_bytes([o[16], o[17]]), u16::from_le_bytes([o[18], o[19]]));
                    if bg != 0 {
                        st.max_background = lim(bg);
                    }
                    if cg != 0 {
                        st.congestion = lim(cg);
                    }
                }
            }
            _ => st.conn_error = true,
        }
        st.initialized = true;
        // POSIX_ACL で default_permissions になった
        if st.posix_acl {
            vfs::set_fs_opts(conn.fs, show_opts(&st));
        }
    }
    crate::proc::wakeup(conn.init_chan());
}

/// 待つ人のいない要求の終わり (RELEASE)
fn ignore_end(_: &Rc<Conn>, _: Result<Vec<u8>, i64>) {}

// ---- /dev/fuse ----

/// /dev/fuse の開いた口 (Linux の fuse_dev)。マウントの fd= にわたすと、そのつながりの口になる
pub struct FuseDev {
    conn: RefCell<Option<Rc<Conn>>>,
    /// CAP_SYS_ADMIN (はじめのユーザーの namespace の) で開いた (Linux の file_ns_capable(file, &init_user_ns, ...))
    admin: bool,
}

impl FuseDev {
    fn conn(&self) -> Option<Rc<Conn>> {
        self.conn.borrow().clone()
    }
}

/// サーバーが要求を読む (Linux の fuse_dev_do_read)。size はサーバーの入れ物の大きさで、put が要求をそこへ写す
/// (写せなければ、その要求は待つ人に EIO: Linux と同じ)
fn dev_read(conn: &Rc<Conn>, size: usize, nonblock: bool, put: &mut dyn FnMut(&[u8]) -> Result<(), i64>) -> Result<usize, i64> {
    loop {
        let min = MIN_READ_BUFFER.max(IN_HEADER + WRITE_IN + conn.st.borrow().max_write as usize);
        if size < min {
            return Err(crate::why::inval());
        }
        let (int, forget, req) = {
            let mut st = conn.st.borrow_mut();
            if !st.connected {
                return Err(-ENODEV);
            }
            if let Some(r) = st.interrupts.pop_front() {
                (Some(r), None, None)
            } else if !st.forgets.is_empty()
                && (st.pending.is_empty() || {
                    st.forget_batch -= 1;
                    st.forget_batch >= 0
                })
            {
                (None, Some(read_forget(&mut st, size)), None)
            } else {
                if !st.forgets.is_empty() && st.forget_batch <= -8 {
                    st.forget_batch = 16;
                }
                (None, None, st.pending.pop_front())
            }
        };
        // 忘れた inode: 答えはない (写せなければ、なくなる: Linux と同じ)
        if let Some(m) = forget {
            put(&m)?;
            return Ok(m.len());
        }
        // 割りこみ: unique は要求のものに 1 を足して、中身は要求の unique
        if let Some(r) = int {
            let mut m = Vec::with_capacity(IN_HEADER + 8);
            put32(&mut m, (IN_HEADER + 8) as u32);
            put32(&mut m, INTERRUPT);
            put64(&mut m, r.unique.get() | INT_REQ_BIT);
            m.resize(IN_HEADER, 0);
            put64(&mut m, r.unique.get());
            if let Err(e) = put(&m) {
                // 写せなければ、あとでもう一度
                conn.st.borrow_mut().interrupts.push_front(r);
                return Err(e);
            }
            return Ok(m.len());
        }
        if let Some(r) = req {
            // 入れ物に入らない要求は、待っている人に EIO (Linux と同じ。読みなおす)
            let (len, op) = {
                let m = r.msg.borrow();
                (m.len(), u32_at(&m, 4))
            };
            if size < len {
                conn.finish(&r, Err(-EIO));
                continue;
            }
            // 写すあいだは借りない (眠ることがある)
            let m = r.msg.take();
            let copied = put(&m);
            r.msg.replace(m);
            if let Err(e) = copied {
                conn.finish(&r, Err(-EIO));
                return Err(e);
            }
            // 写すあいだに切れた: どの並びにもいなかったので、ここで終わらせる (Linux の fuse_dev_do_read の err_unlock)
            if !conn.st.borrow().connected {
                conn.finish(&r, Err(-ECONNABORTED));
                return Err(-ENODEV);
            }
            r.state.set(SENT);
            // 答えのない要求 (force の FORGET、NOTIFY_REPLY) は読まれたら終わり (Linux の FR_ISREPLY のないもの)
            if op == FORGET || op == NOTIFY_REPLY {
                conn.finish(&r, Ok(Vec::new()));
                return Ok(len);
            }
            // 写しているあいだ (ページを読みこんで眠るかもしれない) に切れていたら、だれも終わらせてくれない
            if !conn.st.borrow().connected {
                conn.finish(&r, Err(-ECONNABORTED));
                return Err(-ENODEV);
            }
            conn.st.borrow_mut().processing.insert(r.unique.get(), r.clone());
            if r.interrupted.get() {
                conn.queue_interrupt(&r);
            }
            return Ok(len);
        }
        if nonblock {
            return Err(-EAGAIN);
        }
        crate::proc::sleep(conn.chan())?;
    }
}

/// FORGET か BATCH_FORGET を 1 つ作る (Linux の fuse_read_forget): 1 つだけ待っているか、サーバーが 7.16 より前なら
/// FORGET、ほかは入れ物に入るだけ BATCH_FORGET にまとめる。unique はこのときにつける。uid、gid、pid は 0
fn read_forget(st: &mut St, size: usize) -> Vec<u8> {
    st.reqctr += 2;
    let mut m = Vec::new();
    if st.minor < 16 || st.forgets.len() == 1 {
        let (nodeid, nlookup) = st.forgets.pop_front().unwrap();
        put32(&mut m, (IN_HEADER + 8) as u32);
        put32(&mut m, FORGET);
        put64(&mut m, st.reqctr);
        put64(&mut m, nodeid);
        m.resize(IN_HEADER, 0);
        put64(&mut m, nlookup);
        return m;
    }
    let n = st.forgets.len().min((size - IN_HEADER - 8) / 16);
    put32(&mut m, (IN_HEADER + 8 + n * 16) as u32);
    put32(&mut m, BATCH_FORGET);
    put64(&mut m, st.reqctr);
    m.resize(IN_HEADER, 0);
    put32(&mut m, n as u32);
    put32(&mut m, 0);
    for (nodeid, nlookup) in st.forgets.drain(..n) {
        put64(&mut m, nodeid);
        put64(&mut m, nlookup);
    }
    m
}

/// サーバーが答えを書く (Linux の fuse_dev_do_write)
const DEV_WRITE_MAX: usize = 64 << 20;

fn dev_write(conn: &Rc<Conn>, src: &[u8]) -> Result<usize, i64> {
    if src.len() < OUT_HEADER {
        return Err(crate::why::inval());
    }
    let (len, error, unique) = (u32_at(src, 0) as usize, u32_at(src, 4) as i32, u64_at(src, 8));
    if len != src.len() {
        return Err(crate::why::inval());
    }
    // unique 0 は知らせ (error が種類)。INIT のあと、つながっているあいだだけ
    if unique == 0 {
        {
            let st = conn.st.borrow();
            if !st.initialized || !st.connected || st.conn_error {
                return Err(crate::why::inval());
            }
        }
        return notify(conn, error, &src[OUT_HEADER..]).map(|_| src.len());
    }
    if error <= -512 || error > 0 {
        return Err(crate::why::inval());
    }
    let r = {
        let st = conn.st.borrow();
        if st.connected { st.processing.get(&(unique & !INT_REQ_BIT)).cloned() } else { None }
    };
    let Some(r) = r else { return Err(-ENOENT) };
    // 割りこみの答え: ENOSYS なら二度と送らない、EAGAIN ならもう一度
    if unique & INT_REQ_BIT != 0 {
        if src.len() != OUT_HEADER {
            return Err(crate::why::inval());
        }
        if error as i64 == -ENOSYS {
            conn.set_no(NO_INTERRUPT);
        } else if error as i64 == -EAGAIN {
            conn.queue_interrupt(&r);
        }
        return Ok(src.len());
    }
    conn.st.borrow_mut().processing.remove(&r.unique.get());
    conn.answered.set(crate::timer::ticks());
    let body = &src[OUT_HEADER..];
    // 形のまちがい: 書いた人に EINVAL、待っている人に EIO
    let (werr, ans) = if error != 0 {
        if body.is_empty() { (false, Err(error as i64)) } else { (true, Err(-EIO)) }
    } else if body.len() > r.out || (body.len() < r.out && !r.argvar) {
        (true, Err(-EIO))
    } else {
        (false, Ok(body.to_vec()))
    };
    conn.finish(&r, ans);
    if werr { Err(crate::why::inval()) } else { Ok(src.len()) }
}

/// サーバーからの知らせ (Linux の fuse_notify)。知らない番号は EINVAL
fn notify(conn: &Rc<Conn>, code: i32, b: &[u8]) -> Result<(), i64> {
    const POLL: i32 = 1;
    const INVAL_INODE: i32 = 2;
    const INVAL_ENTRY: i32 = 3;
    const STORE: i32 = 4;
    const RETRIEVE: i32 = 5;
    const DELETE: i32 = 6;
    const RESEND: i32 = 7;
    const INC_EPOCH: i32 = 8;
    const PRUNE: i32 = 9;
    let inval = crate::why::inval;
    match code {
        // poll で起こしを頼んだ口 (kh) を起こす。知らない kh は何もしない
        POLL => {
            if b.len() != 8 {
                return Err(inval());
            }
            conn.wake_polls(Some(u64_at(b, 0)));
            Ok(())
        }
        // 属性と、off が 0 より小さくなければ、そこから len (0 以下なら終わりまで) のページを捨てる
        INVAL_INODE => {
            if b.len() != 24 {
                return Err(inval());
            }
            let n = conn.node(u64_at(b, 0)).ok_or(-ENOENT)?;
            let (off, len) = (u64_at(b, 8) as i64, u64_at(b, 16) as i64);
            n.forget_acls();
            let mut st = n.st.borrow_mut();
            st.attr_until = 0;
            if off >= 0 {
                let first = off as u64 / PAGE as u64;
                let last = if len <= 0 { u64::MAX } else { (off as u64 + len as u64 - 1) / PAGE as u64 };
                st.pages.retain(|&p, _| p < first || p > last);
                st.notup.retain(|&p| p < first || p > last);
                st.ra_mark.retain(|&p| p < first || p > last);
            }
            Ok(())
        }
        INVAL_ENTRY | DELETE => notify_entry(conn, code == DELETE, b),
        STORE => notify_store(conn, b),
        RETRIEVE => notify_retrieve(conn, b),
        // 答えていない要求を送りなおす (中身は見ない)
        RESEND => {
            conn.resend();
            Ok(())
        }
        // 名前の覚えの世代を進める (中身は見ない)
        INC_EPOCH => {
            conn.st.borrow_mut().epoch += 1;
            Ok(())
        }
        // count と nodeid の並び
        PRUNE => {
            if b.len() < 16 || (b.len() - 16) as u64 != u32_at(b, 0) as u64 * 8 {
                return Err(inval());
            }
            for i in 0..u32_at(b, 0) as usize {
                conn.prune_node(u64_at(b, 16 + i * 8));
            }
            Ok(())
        }
        _ => Err(inval()),
    }
}

/// INVAL_ENTRY (parent、namelen、flags、名前) と DELETE (parent、child、namelen、名前): Linux の fuse_reverse_inval_entry。
/// 親がなければ ENOENT、ディレクトリでなければ ENOTDIR、名前を覚えていなければ ENOENT。親の属性を捨て、名前の覚えを
/// 捨てる (FUSE_EXPIRE_ONLY なら期限を切るだけ)。DELETE は、そのあとで child の nodeid がちがえば ENOENT、合えば
/// リンクの数を 0 に (ディレクトリなら、使っていない下の覚えを捨てて、まだ下にあれば ENOTEMPTY)。名前の終わりの NUL
/// は見ない (Linux も 0 を書く)
fn notify_entry(conn: &Rc<Conn>, delete: bool, b: &[u8]) -> Result<(), i64> {
    const EXPIRE_ONLY: u32 = 1;
    let head = if delete { 24 } else { 16 };
    if b.len() < head {
        return Err(crate::why::inval());
    }
    let nl = u32_at(b, if delete { 16 } else { 8 }) as usize;
    if nl > conn.name_max() {
        return Err(-ENAMETOOLONG);
    }
    if b.len() != head + nl + 1 {
        return Err(crate::why::inval());
    }
    let (child, flags) = if delete { (u64_at(b, 8), 0) } else { (0, u32_at(b, 12)) };
    let parent = conn.node(u64_at(b, 0)).ok_or(-ENOENT)?;
    if !parent.meta().is_dir() {
        return Err(-vfs::ENOTDIR);
    }
    // aios は UTF-8 でない名前を覚えない
    let name = core::str::from_utf8(&b[head..head + nl]).map_err(|_| -ENOENT)?;
    let entry = parent.st.borrow().entries.get(name).map(|e| e.0.clone()).ok_or(-ENOENT)?;
    let gone = {
        let mut st = parent.st.borrow_mut();
        st.attr_until = 0;
        if flags & EXPIRE_ONLY != 0 {
            if let Some(e) = st.entries.get_mut(name) {
                e.1 = 0;
            }
            None
        } else {
            st.entries.remove(name)
        }
    };
    drop(gone);
    let Some(n) = entry.filter(|_| child != 0) else { return Ok(()) };
    if n.nodeid != child {
        return Err(-ENOENT);
    }
    if n.meta().is_dir() {
        n.prune();
        if n.st.borrow().entries.values().any(|e| e.0.is_some()) {
            return Err(-vfs::ENOTEMPTY);
        }
    }
    n.st.borrow_mut().meta.nlink = 0;
    Ok(())
}

/// STORE (nodeid、offset、size、中身): ページのキャッシュに書く (Linux の fuse_notify_store)。ふつうのファイルでなければ
/// EINVAL。終わりより先なら大きさも伸ばして属性を捨てる (fuse_write_update_attr)。覚えているページ (共有で写して
/// いるものも) は書きかえ、ないページは、はじめからまるごとか、ファイルの終わりまでのときだけ (のこりを 0 で) 覚える
fn notify_store(conn: &Rc<Conn>, b: &[u8]) -> Result<(), i64> {
    if b.len() < 24 {
        return Err(crate::why::inval());
    }
    let (nodeid, off, size) = (u64_at(b, 0), u64_at(b, 8), u32_at(b, 16) as usize);
    if b.len() - 24 != size || off >= MAX_LFS_FILESIZE {
        return Err(crate::why::inval());
    }
    let n = conn.node(nodeid).ok_or(-ENOENT)?;
    if n.meta().mode & S_IFMT != S_IFREG {
        return Err(crate::why::inval());
    }
    let num = (size as u64).min(MAX_LFS_FILESIZE - off) as usize;
    let (off, end) = (off as usize, off as usize + num);
    let mut fsize = n.meta().size as usize;
    if end > fsize {
        fsize = end;
        let mut st = n.st.borrow_mut();
        st.meta.size = end as u64;
        st.attr_until = 0;
    }
    let mut pos = off;
    while pos < end {
        let (pg, at) = (pos / PAGE, pos % PAGE);
        let nr = (PAGE - at).min(end - pos);
        let src = &b[24 + pos - off..24 + pos - off + nr];
        crate::vm::with_own_page(n.id(), pg, |p| p[at..at + nr].copy_from_slice(src));
        let mut st = n.st.borrow_mut();
        match st.pages.get_mut(&(pg as u64)) {
            Some(p) => p[at..at + nr].copy_from_slice(src),
            None if at == 0 && (nr == PAGE || fsize == end) => {
                let mut p = alloc::vec![0u8; PAGE];
                p[..nr].copy_from_slice(src);
                st.pages.insert(pg as u64, p);
                st.notup.remove(&(pg as u64));
            }
            // 一部だけなら書きかけ (Linux の filemap_grab_folio は folio を作る)
            None => {
                st.notup.insert(pg as u64);
            }
        }
        pos += nr;
    }
    Ok(())
}

/// RETRIEVE (notify_unique、nodeid、offset、size): キャッシュにあるページを、サーバーの決めた unique の NOTIFY_REPLY で
/// 返す (Linux の fuse_retrieve)。max_write と、終わりまでと、max_pages まで。はじめのないページの前で止める
fn notify_retrieve(conn: &Rc<Conn>, b: &[u8]) -> Result<(), i64> {
    if b.len() != 32 {
        return Err(crate::why::inval());
    }
    let (unique, nodeid, off, size) = (u64_at(b, 0), u64_at(b, 8), u64_at(b, 16), u32_at(b, 24) as usize);
    if off >= MAX_LFS_FILESIZE {
        return Err(crate::why::inval());
    }
    let n = conn.node(nodeid).ok_or(-ENOENT)?;
    if n.meta().mode & S_IFMT != S_IFREG {
        return Err(crate::why::inval());
    }
    let (_, max_write, max_pages) = conn.limits();
    let fsize = n.meta().size;
    let mut num = size.min(max_write);
    if off > fsize {
        num = 0;
    } else if num as u64 > fsize - off {
        num = (fsize - off) as usize;
    }
    let off = off as usize;
    let pages = (num + off % PAGE).div_ceil(PAGE).min(max_pages);
    num = num.min(pages * PAGE);
    let mut data = Vec::with_capacity(num);
    let mut pos = off;
    let mut taken = 0;
    while num > 0 && taken < pages {
        let (pg, at) = (pos / PAGE, pos % PAGE);
        let nr = (PAGE - at).min(num);
        let got = crate::vm::with_own_page(n.id(), pg, |p| data.extend_from_slice(&p[at..at + nr]));
        if got.is_none() {
            let st = n.st.borrow();
            let Some(p) = st.pages.get(&(pg as u64)) else { break };
            data.extend_from_slice(&p[at..at + nr]);
        }
        taken += 1;
        pos += nr;
        num -= nr;
    }
    // fuse_notify_retrieve_in (fuse_write_in と同じ大きさ): dummy1、offset、size、dummy2、dummy3、dummy4
    let mut a = Vec::with_capacity(40);
    put64(&mut a, 0);
    put64(&mut a, off as u64);
    put32(&mut a, data.len() as u32);
    put32(&mut a, 0);
    put64(&mut a, 0);
    put64(&mut a, 0);
    conn.notify_reply(unique, nodeid, &[&a, &data])
}

impl FileOps for FuseDev {
    fn describe(&self) -> String {
        "/dev/fuse".into()
    }
    fn class(&self) -> usize {
        7
    }
    fn opened(&self) -> bool {
        true
    }
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        let c = self.conn().ok_or(-EPERM)?;
        let size = dst.len();
        dev_read(&c, size, nonblock, &mut |m| {
            dst[..m.len()].copy_from_slice(m);
            Ok(())
        })
    }
    fn write(&self, src: &[u8], _nonblock: bool) -> Result<usize, i64> {
        let c = self.conn().ok_or(-EPERM)?;
        dev_write(&c, src)
    }
    /// read / readv: 入れ物を分けずに、そのまま写す (sysfile の 64 KiB ずつでは、max_write の大きな入れ物が EINVAL に
    /// なる。fuser (mcpfs) の入れ物は 16 MiB)
    fn readv(&self, f: &crate::file::FileRef, iov: &[(usize, usize)], nowait: bool) -> Option<Result<i64, i64>> {
        Some((|| {
            let (readable, nonblock) = {
                let b = f.borrow();
                (b.readable(), b.flags & crate::file::O_NONBLOCK != 0)
            };
            if !readable {
                return Err(-9);
            }
            let c = self.conn().ok_or(-EPERM)?;
            let size = crate::sysfile::iov_total(iov)?;
            let n = dev_read(&c, size, nonblock || nowait, &mut |m| {
                let mut done = 0;
                for &(base, len) in iov {
                    if done >= m.len() {
                        break;
                    }
                    let k = len.min(m.len() - done);
                    crate::proc::put_user(base, &m[done..done + k])?;
                    done += k;
                }
                Ok(())
            })?;
            Ok(n as i64)
        })())
    }
    /// write / writev: 1 つの答えを 1 度に
    fn writev(&self, f: &crate::file::FileRef, iov: &[(usize, usize)], _nowait: bool, _nosignal: bool) -> Option<Result<i64, i64>> {
        Some((|| {
            if !f.borrow().writable() {
                return Err(-9);
            }
            let c = self.conn().ok_or(-EPERM)?;
            let total = crate::sysfile::iov_total(iov)?;
            // 頭の len が合わないものは、写す前に (大きすぎる長さで、メモリをみなとらない)
            if total < OUT_HEADER {
                return Err(crate::why::inval());
            }
            let mut head = [0u8; 4];
            let mut got = 0;
            for &(base, len) in iov {
                let k = len.min(4 - got);
                crate::proc::get_user(base, &mut head[got..got + k])?;
                got += k;
            }
            if u32::from_le_bytes(head) as usize != total {
                return Err(crate::why::inval());
            }
            if total > DEV_WRITE_MAX {
                return Err(-12);
            }
            let mut tmp = crate::heap::try_vec(total, true)?;
            let mut done = 0;
            for &(base, len) in iov {
                crate::proc::get_user(base, &mut tmp[done..done + len])?;
                done += len;
            }
            dev_write(&c, &tmp).map(|n| n as i64)
        })())
    }
    fn readiness(&self) -> (bool, bool, bool) {
        match self.conn() {
            None => (false, true, true),
            Some(c) => {
                let st = c.st.borrow();
                (!st.connected || !st.pending.is_empty() || !st.interrupts.is_empty() || !st.forgets.is_empty(), true, !st.connected)
            }
        }
    }
    /// Linux の fuse_dev_poll: マウントの前と切れたあとは POLLERR だけ
    fn poll_mask(&self) -> Option<u32> {
        use crate::file::{POLLERR, POLLOUT, POLLRDNORM, POLLWRNORM};
        let Some(c) = self.conn() else { return Some(POLLERR) };
        let st = c.st.borrow();
        Some(if !st.connected {
            POLLERR
        } else if !st.pending.is_empty() || !st.interrupts.is_empty() || !st.forgets.is_empty() {
            POLLOUT | POLLWRNORM | 1 | POLLRDNORM
        } else {
            POLLOUT | POLLWRNORM
        })
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        self.conn().map(|c| alloc::vec![c.chan()])
    }
    fn event_gen(&self) -> u64 {
        self.conn().map_or(0, |c| c.st.borrow().generation)
    }
    fn release(&self) {
        let Some(c) = self.conn.borrow_mut().take() else { return };
        let last = {
            let mut st = c.st.borrow_mut();
            st.devs -= 1;
            st.devs == 0
        };
        if last {
            c.abort();
        }
    }
}

/// /dev/fuse を置く (main.rs から)
pub fn init() {
    crate::file::register_chrdev(MAJOR, |mi, _| {
        (mi == MINOR).then(|| {
            let admin = crate::cred::current().capable_noaudit(crate::cred::CAP_SYS_ADMIN);
            Ok(Kind::Ops(Rc::new(FuseDev { conn: RefCell::new(None), admin })))
        })
    });
    // 0666: Linux の devtmpfs は 0600 で、udev の規則 (50-udev-default.rules の KERNEL=="fuse", MODE="0666") がだれでも
    // 開けるようにする。aios には udev がないのでここで (/dev/dri と同じ)。fusermount3 は setfsuid で呼んだ人になってから
    // 開くので、0600 だと root のほかはマウントできない
    crate::fs::add_dev("fuse", 0o666, false, MAJOR, MINOR);
}

/// マウントのオプション (Linux の fuse_fs_context)
#[derive(Default)]
struct Opts {
    dev: Option<Rc<FuseDev>>,
    rootmode: Option<u32>,
    uid: Option<u32>,
    gid: Option<u32>,
    dp: bool,
    ao: bool,
    max_read: Option<u32>,
    blksize: Option<u32>,
}

/// オプションを読む (Linux の fuse_parse_param): fd=、rootmode= (8 進)、user_id=、group_id=、default_permissions、
/// allow_other、max_read=、subtype=、blksize= (fuseblk だけ)。知らないもの、形のまちがいは EINVAL。fd が開いていなければ
/// EBADF、/dev/fuse でなければ EINVAL
fn parse_opts(data: &str, blk: bool) -> Result<Opts, i64> {
    let inval = crate::why::inval;
    let mut o = Opts::default();
    for opt in data.split(',').filter(|o| !o.is_empty()) {
        let (k, v) = opt.split_once('=').map_or((opt, None), |(k, v)| (k, Some(v)));
        let num = |v: Option<&str>, radix: u32| v.and_then(|v| u32::from_str_radix(v, radix).ok()).ok_or_else(inval);
        match k {
            "fd" => {
                let n = num(v, 10)?;
                let f = crate::sysfile::file_of(n as u64)?;
                if o.dev.is_some() {
                    return Err(inval());
                }
                o.dev = Some(f.borrow().kind.ops::<FuseDev>().ok_or_else(inval)?);
            }
            "rootmode" => {
                let m = num(v, 8)?;
                if !valid_type(m) {
                    return Err(inval());
                }
                o.rootmode = Some(m);
            }
            // 番号は、マウントする人のユーザーの namespace のもの (Linux の make_kuid(fc->user_ns, ...))
            "user_id" => o.uid = Some(crate::ns::take_uid(num(v, 10)?)?),
            "group_id" => o.gid = Some(crate::ns::take_gid(num(v, 10)?)?),
            "default_permissions" if v.is_none() => o.dp = true,
            "allow_other" if v.is_none() => o.ao = true,
            "max_read" => o.max_read = Some(num(v, 10)?),
            "subtype" if v.is_some() => {}
            "blksize" if blk => o.blksize = Some(num(v, 10)?),
            _ => return Err(inval()),
        }
    }
    Ok(o)
}

/// mount -t fuse (vfs::register_filesystem): オプションは parse_opts (fd=、rootmode=、user_id=、group_id= は要る。blksize= は
/// EINVAL)。すでにマウントした口なら、そのつながりの根 (Linux の fuse_test_super)
pub fn mount(data: &str) -> Result<InodeRef, i64> {
    let o = parse_opts(data, false)?;
    let (Some(dev), Some(_), Some(_), Some(_)) = (&o.dev, o.rootmode, o.uid, o.gid) else { return Err(crate::why::inval()) };
    if let Some(c) = dev.conn() {
        return c.root().map(|r| r as InodeRef).ok_or(-ENOTCONN);
    }
    new_conn(o, None)
}

/// mount -t fuseblk (vfs::register_filesystem_dev。Linux の fuseblk_fs_type と get_tree_bdev): オプションを読んでから、
/// もとがなければ EINVAL、もとのブロック装置をたどる (sysfile::lookup_bdev: ENOTBLK ...)。同じ装置のマウントがあれば、
/// その根 (読むだけかがちがえば EBUSY: Linux の sget_dev)。なければ装置を開き (ENXIO)、書くのに読むだけの装置は
/// EACCES、オプションがそろわなければ EINVAL、blksize= (既定 512) は 2 のべきで、装置の論理ブロックから 4096 まで
/// (ほかは EINVAL: Linux の sb_set_blocksize)。st_dev は装置の番号で、umount で DESTROY、sync と syncfs で SYNCFS
pub fn mount_blk(source: Option<&str>, data: &str, ro: bool) -> Result<InodeRef, i64> {
    const EBUSY: i64 = 16;
    let inval = crate::why::inval;
    let o = parse_opts(data, true)?;
    let bd = crate::sysfile::lookup_bdev(source.ok_or_else(inval)?)?;
    let same = CONNS.get().iter().filter_map(|w| w.upgrade()).find(|c| {
        let st = c.st.borrow();
        st.active && st.bdev.as_ref().is_some_and(|(d, _)| *d == bd)
    });
    if let Some(c) = same {
        if vfs::sb_ro(c.fs) != ro {
            return Err(-EBUSY);
        }
        return c.root().map(|r| r as InodeRef).ok_or(-ENOTCONN);
    }
    let file = crate::file::open_blkdev(bd.0, bd.1, crate::file::O_EXCL | if ro { crate::file::O_RDONLY } else { crate::file::O_RDWR })?;
    let (dev_ro, lbs) = match &file {
        Kind::Ops(f) => f.bdev().unwrap_or((false, 512)),
        _ => (false, 512),
    };
    if !ro && dev_ro {
        return Err(-EACCES);
    }
    let (Some(dev), Some(_), Some(_), Some(_)) = (&o.dev, o.rootmode, o.uid, o.gid) else { return Err(inval()) };
    let bs = o.blksize.unwrap_or(512);
    if !bs.is_power_of_two() || !(512..=PAGE as u32).contains(&bs) || bs < lbs || dev.conn().is_some() {
        return Err(inval());
    }
    new_conn(o, Some((bd, file, bs)))
}

/// 新しいつながりと根 (Linux の fuse_fill_super_common)。blk は fuseblk の (装置の番号, 開いた口, blksize)
fn new_conn(o: Opts, blk: Option<((u32, u32), Kind, u32)>) -> Result<InodeRef, i64> {
    let (Some(dev), Some(rootmode), Some(uid), Some(gid)) = (o.dev, o.rootmode, o.uid, o.gid) else { return Err(crate::why::inval()) };
    let (dp, ao, max_read) = (o.dp, o.ao, o.max_read.unwrap_or(u32::MAX));
    let fs = vfs::new_fs_id();
    vfs::set_fs_owner(fs);
    if let Some(((ma, mi), _, _)) = &blk {
        vfs::set_fs_dev(fs, *ma, *mi);
    }
    let blksize = blk.as_ref().map_or(PAGE as u32, |b| b.2);
    let sync_fs = blk.is_some();
    let bdev = blk.map(|(d, f, _)| (d, f));
    start_writeback();
    let conn = Rc::new(Conn {
        fs,
        st: RefCell::new(St {
            connected: true,
            initialized: false,
            conn_error: false,
            max_write: 4096,
            max_read: max_read.max(4096),
            max_pages: DEFAULT_MAX_PAGES,
            ra_pages: (READAHEAD / PAGE) as u32,
            user_id: uid,
            group_id: gid,
            allow_other: ao,
            default_permissions: dp,
            ioctl_dir: false,
            no: 0,
            reqctr: 0,
            pending: VecDeque::new(),
            processing: BTreeMap::new(),
            interrupts: VecDeque::new(),
            forgets: VecDeque::new(),
            forget_batch: 16,
            active: true,
            minor: 0,
            rdplus: false,
            rdplus_auto: false,
            writeback_cache: false,
            posix_acl: false,
            setxattr_ext: false,
            nodes: BTreeMap::new(),
            root: Weak::new(),
            devs: 1,
            generation: 0,
            epoch: 1,
            name_max: NAME_LOW_MAX,
            khctr: 0,
            polled: BTreeMap::new(),
            max_background: DEFAULT_MAX_BACKGROUND,
            congestion: DEFAULT_MAX_BACKGROUND * 3 / 4,
            ctl: true,
            born: crate::timer::epoch_ns(),
            bdev,
            blksize,
            sync_fs,
            syncfs_capable: dev.admin,
            no_bmap: false,
            no_rename2: false,
        }),
        waiting: Rc::new(Cell::new(0)),
        answered: Cell::new(0),
    });
    // 根は rootmode で、属性はまだ覚えていない (はじめの stat で GETATTR: Linux の fuse_get_root_inode)
    let root = Node::new(&conn, ROOT_ID, Meta { ino: ROOT_ID, mode: rootmode, nlink: 1, ..Meta::default() });
    conn.st.borrow_mut().root = Rc::downgrade(&root);
    let opts = show_opts(&conn.st.borrow());
    vfs::set_fs_opts(fs, opts);
    *dev.conn.borrow_mut() = Some(conn.clone());
    let l = CONNS.get();
    l.retain(|w| w.strong_count() > 0);
    l.push(Rc::downgrade(&conn));
    send_init(&conn);
    Ok(root)
}

/// mountinfo のオプション (Linux の fuse_show_options。INIT の答えの POSIX_ACL で default_permissions も)
fn show_opts(st: &St) -> String {
    let mut opts = alloc::format!(",user_id={},group_id={}", crate::ns::show_uid(st.user_id), crate::ns::show_gid(st.group_id));
    if st.default_permissions {
        opts.push_str(",default_permissions");
    }
    if st.allow_other {
        opts.push_str(",allow_other");
    }
    if st.max_read != u32::MAX {
        opts.push_str(&alloc::format!(",max_read={}", st.max_read));
    }
    if st.bdev.is_some() && st.blksize != 512 {
        opts.push_str(&alloc::format!(",blksize={}", st.blksize));
    }
    opts
}

/// いまあるつながり (drop_caches が覚えを捨てる相手)
static CONNS: crate::cell::Bkl<Vec<Weak<Conn>>> = crate::cell::Bkl::new(Vec::new());

/// /proc/sys/vm/drop_caches (sysctl.rs): 1 は読んだページのキャッシュ、2 は使われていない名前と inode の覚え (捨てた
/// inode は FORGET でサーバーに返る)
pub fn drop_caches(what: usize) {
    let conns: Vec<Rc<Conn>> = CONNS.get().iter().filter_map(|w| w.upgrade()).collect();
    for c in conns {
        if what & 1 != 0 {
            let nodes: Vec<Rc<Node>> = c.st.borrow().nodes.values().filter_map(|w| w.upgrade()).collect();
            for n in &nodes {
                n.st.borrow_mut().drop_pages();
            }
        }
        let root = c.st.borrow().root.upgrade();
        if what & 2 != 0
            && let Some(r) = root
        {
            r.prune();
        }
    }
}

// ---- inode ----

/// サーバーの 1 つのもの (nodeid。Linux の fuse_inode)
pub struct Node {
    conn: Rc<Conn>,
    nodeid: u64,
    me: Weak<Node>,
    /// サーバーが名前を知らせた (LOOKUP、MKNOD、MKDIR、SYMLINK、LINK、CREATE、READDIRPLUS の答えの) 数。捨てるときに FORGET で返す
    nlookup: Cell<u64>,
    /// 書いている途中 (write_lock)
    writing: Cell<bool>,
    st: RefCell<NodeSt>,
}

/// ファイルに書いているあいだ (Linux の inode_lock)。落とすと次の人を起こす
struct Writing<'a>(&'a Node);

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        self.0.writing.set(false);
        crate::proc::wakeup(&self.0.writing as *const _ as usize);
    }
}

/// POSIX ACL の覚え (Linux の i_acl と i_default_acl)
#[derive(Default)]
enum AclCache {
    /// まだ聞いていない (忘れた: Linux の ACL_NOT_CACHED)
    #[default]
    NotCached,
    /// 覚えない (POSIX_ACL がわかる前に作った inode。根もそう: Linux の fuse_init_inode の ACL_DONT_CACHE)
    DontCache,
    Cached(Option<vfs::acl::Acl>),
}

#[derive(Default)]
struct NodeSt {
    meta: Meta,
    blksize: u32,
    /// 属性を覚えている期限 (起動からの ns。0 は覚えていない)
    attr_until: u64,
    /// 読んだので atime が古い (Linux の inval_mask の STATX_ATIME: 次の stat は聞きなおす)
    atime_stale: bool,
    /// 名前の覚え (ディレクトリ): (inode か「ない」, 期限, 覚えた世代 (Conn の epoch))
    entries: BTreeMap<String, (Option<Rc<Node>>, u64, u64)>,
    /// ページのキャッシュ (ページの番号 → 中身)
    pages: BTreeMap<u64, Vec<u8>>,
    /// 書きかけのページ (Linux の uptodate でない folio: キャッシュになかったページに、その一部だけを書いた・STORE した、
    /// 書けなかった)。中身はないが、先読みはとばし、読むときはそのページだけを READ
    notup: alloc::collections::BTreeSet<u64>,
    /// 先読みの印のページ (Linux の PG_readahead: ここまで読んだら次の先読み。キャッシュにあるページだけ)
    ra_mark: alloc::collections::BTreeSet<u64>,
    /// 前の読みのあとに LOOKUP したか、READDIRPLUS で覚えた名前を使った: 次の READDIR も READDIRPLUS に (ディレクトリ。
    /// Linux の FUSE_I_ADVISE_RDPLUS)
    advise_rdplus: bool,
    /// READDIRPLUS_AUTO の READDIRPLUS で覚えて、まだ使っていない (Linux の FUSE_I_INIT_RDPLUS)
    init_rdplus: bool,
    /// 属性を一度は覚えた (書き戻しのキャッシュは、そのあと大きさと時刻をカーネルのものに)
    have_attr: bool,
    /// 書き戻しのキャッシュ: write で書いて、まだ書き出していないページ (中身は pages か、写しのページ)
    dirty: alloc::collections::BTreeSet<u64>,
    /// 書き戻しのキャッシュ: 更新時刻を変えて、まだ SETATTR で送っていない (Linux の I_DIRTY_SYNC)
    times_dirty: bool,
    /// dirty か times_dirty になった tick (Linux の dirtied_when: ときどきの書き出しが古いものから)
    dirtied: Option<u64>,
    /// 書き戻しのキャッシュの、書ける開いた口の fh (あとのものほどうしろ: Linux の fi->write_files。書き出しはいちばん
    /// 新しいもので)
    wfh: Vec<u64>,
    /// 書き戻しのキャッシュの FLUSH のあと: 次の stat は聞きなおす (Linux の inval_mask の STATX_BLOCKS)
    blocks_stale: bool,
    /// POSIX ACL の覚え (access と default)
    acl: [AclCache; 2],
    /// ACL を忘れるたびに増える (聞いているあいだに忘れたら覚えない: Linux の uncached_acl_sentinel)
    acl_gen: u64,
}

impl NodeSt {
    /// キャッシュのページをみな捨てる (書きかけの印も)
    fn drop_pages(&mut self) {
        // 書き戻しのキャッシュの、まだ書き出していないページはのこす
        let dirty = &self.dirty;
        self.pages.retain(|p, _| dirty.contains(p));
        self.notup.clear();
        self.ra_mark.clear();
    }

    /// キャッシュにある (先読みはとばす: 書きかけも)
    fn present(&self, pg: u64) -> bool {
        self.pages.contains_key(&pg) || self.notup.contains(&pg)
    }
}

/// だれも持たなくなった inode (Linux の fuse_evict_inode): 下の名前の覚えを先に捨て (Linux の dentry は親をつかむので、
/// 子が先に消える)、知らせた数 (nlookup) を FORGET でサーバーに返す (マウントのあいだだけ。根は返さない)
impl Drop for Node {
    fn drop(&mut self) {
        // 1 つずつ (ふつうに落とすと、深い木でカーネルのスタックがあふれる)
        let mut kids: Vec<Rc<Node>> = core::mem::take(&mut self.st.get_mut().entries).into_values().filter_map(|e| e.0).collect();
        while let Some(k) = kids.pop() {
            if Rc::strong_count(&k) == 1 {
                kids.extend(core::mem::take(&mut k.st.borrow_mut().entries).into_values().filter_map(|e| e.0));
            }
        }
        let n = self.nlookup.get();
        if self.nodeid != ROOT_ID && n > 0 {
            self.conn.queue_forget(self.nodeid, n);
        }
        let mut st = self.conn.st.borrow_mut();
        if st.nodes.get(&self.nodeid).is_some_and(|w| w.ptr_eq(&self.me)) {
            st.nodes.remove(&self.nodeid);
        }
    }
}

impl Node {
    fn new(conn: &Rc<Conn>, nodeid: u64, meta: Meta) -> Rc<Node> {
        let acl = if conn.st.borrow().posix_acl { [AclCache::NotCached, AclCache::NotCached] } else { [AclCache::DontCache, AclCache::DontCache] };
        let n = Rc::new_cyclic(|me| Node {
            conn: conn.clone(),
            nodeid,
            me: me.clone(),
            nlookup: Cell::new(0),
            writing: Cell::new(false),
            st: RefCell::new(NodeSt { meta, acl, ..NodeSt::default() }),
        });
        conn.st.borrow_mut().nodes.insert(nodeid, Rc::downgrade(&n));
        n
    }

    fn rc(&self) -> Rc<Node> {
        self.me.upgrade().unwrap()
    }

    /// 読んだページを捨てる。写しのページキャッシュ (vm の PRIV) にあるものも (Linux の invalidate_inode_pages2:
    /// ページキャッシュは 1 つ)
    fn invalidate(&self) {
        self.st.borrow_mut().drop_pages();
        crate::vm::file_changed(self.id());
    }

    /// SETXATTR (値があれば) か REMOVEXATTR (Linux の fuse_setxattr と fuse_removexattr)。SETXATTR の頭は SETXATTR_EXT
    /// なら size、flags、setxattr_flags、pad の 16 バイト、でなければ前の 8 バイト。ENOSYS なら、それからは EOPNOTSUPP
    fn set_xattr(&self, name: &str, value: Option<&[u8]>, flags: u32, extra: u32) -> Result<(), i64> {
        let (op, no) = if value.is_some() { (SETXATTR, NO_SETXATTR) } else { (REMOVEXATTR, NO_REMOVEXATTR) };
        if !self.conn.has(no) {
            return Err(-EOPNOTSUPP);
        }
        let r = match value {
            Some(v) => {
                let mut a = Vec::with_capacity(16);
                put32(&mut a, v.len() as u32);
                put32(&mut a, flags);
                if self.conn.st.borrow().setxattr_ext {
                    put32(&mut a, extra);
                    put32(&mut a, 0);
                }
                self.conn.request(op, self.nodeid, &[&a, &cname(name), v], 0, false, How::Normal)
            }
            None => self.conn.request(op, self.nodeid, &[&cname(name)], 0, false, How::Normal),
        };
        match r {
            Err(e) if e == -ENOSYS => {
                self.conn.set_no(no);
                Err(-EOPNOTSUPP)
            }
            r => {
                self.stale();
                r.map(|_| ())
            }
        }
    }

    /// 覚えた ACL を忘れる (Linux の forget_all_cached_acls: 覚えないものはそのまま)。属性を聞きなおすとき、SETATTR、
    /// ACL を書いたとき、名前を LOOKUP で見なおしたとき、INVAL_INODE
    fn forget_acls(&self) {
        let mut st = self.st.borrow_mut();
        st.acl_gen += 1;
        for a in st.acl.iter_mut() {
            if !matches!(a, AclCache::DontCache) {
                *a = AclCache::NotCached;
            }
        }
    }

    /// ACL (Linux の __fuse_get_acl): 覚えていればそれ、なければ GETXATTR をページの大きさで聞く (ENODATA と大きさ 0 は
    /// なし、GETXATTR を持たないサーバーもなし、ERANGE は E2BIG、形のまちがいは EINVAL か EOPNOTSUPP)。覚えられる
    /// inode なら覚える (しくじりは覚えない)
    fn acl(&self, kind: usize) -> Result<Option<vfs::acl::Acl>, i64> {
        let generation = {
            let st = self.st.borrow();
            if let AclCache::Cached(a) = &st.acl[kind] {
                return Ok(a.clone());
            }
            st.acl_gen
        };
        let a = if !self.conn.has(NO_GETXATTR) {
            None
        } else {
            match self.getxattr_sized(vfs::acl::name(kind), PAGE).unwrap() {
                Ok((n, v)) if n > 0 => vfs::acl::from_xattr(&v, &|_, id| Some(id))?,
                Ok(_) => None,
                Err(e) if e == -ENODATA || (e == -EOPNOTSUPP && !self.conn.has(NO_GETXATTR)) => None,
                Err(e) if e == -ERANGE => return Err(-E2BIG),
                Err(e) => return Err(e),
            }
        };
        let mut st = self.st.borrow_mut();
        if st.acl_gen == generation && matches!(st.acl[kind], AclCache::NotCached) {
            st.acl[kind] = AclCache::Cached(a.clone());
        }
        Ok(a)
    }

    /// POSIX_ACL の許し (Linux の generic_permission と check_acl: ACCESS の ACL を、覚えていなければ聞く)
    fn check_acl(&self, cred: &crate::cred::Cred, m: &Meta, want: u32) -> Result<(), i64> {
        let none = matches!(self.st.borrow().acl[0], AclCache::Cached(None));
        cred.check_acl(m, want, none, &mut || self.acl(0))
    }

    fn set_attr(&self, a: &[u8], valid: u64, nsec: u32) {
        let wb = self.conn.wb();
        let mut st = self.st.borrow_mut();
        let mut m = attr_meta(a, st.meta.mode & S_IFMT);
        // 書き戻しのキャッシュのふつうのファイルは、大きさと更新時刻はカーネルのもの (Linux の fuse_get_cache_mask:
        // 書いたものがまだサーバーにない)
        if wb && st.have_attr && m.mode & S_IFMT == S_IFREG {
            m.size = st.meta.size;
            m.mtime = st.meta.mtime;
            m.ctime = st.meta.ctime;
        }
        st.have_attr = true;
        st.blocks_stale = false;
        // 大きさが変わったら読んだページを捨てる (Linux の fuse_change_attributes の truncate_pagecache)
        if m.size != st.meta.size {
            st.drop_pages();
        }
        st.meta = m;
        st.blksize = u32_at(a, 80);
        st.attr_until = until(valid, nsec);
        st.atime_stale = false;
    }

    fn stale(&self) {
        self.st.borrow_mut().attr_until = 0;
    }

    /// GETATTR (fh があれば FUSE_GETATTR_FH で)。覚えた ACL も忘れる (Linux の fuse_perm_getattr と fuse_update_get_attr)
    fn do_getattr(&self, fh: Option<u64>) -> Result<(), i64> {
        self.forget_acls();
        let mut a = Vec::with_capacity(16);
        put32(&mut a, if fh.is_some() { GETATTR_FH } else { 0 });
        put32(&mut a, 0);
        put64(&mut a, fh.unwrap_or(0));
        let o = self.conn.request(GETATTR, self.nodeid, &[&a], 104, false, How::Normal)?;
        let attr = &o[16..104];
        if invalid_attr(attr) || (u32_at(attr, 60) ^ self.meta().mode) & S_IFMT != 0 {
            return Err(-EIO);
        }
        self.set_attr(attr, u64_at(&o, 0), u32_at(&o, 8));
        Ok(())
    }

    /// stat の前 (Linux の fuse_getattr と fuse_update_get_attr): ほかの人は EACCES、覚えが古ければ聞きなおす
    fn refresh(&self, fh: Option<u64>) -> Result<(), i64> {
        if !self.conn.allowed() {
            return Err(-EACCES);
        }
        let stale = {
            let st = self.st.borrow();
            st.atime_stale || st.blocks_stale || !fresh(st.attr_until)
        };
        if stale {
            self.do_getattr(fh)?;
        }
        Ok(())
    }

    /// 使われていない名前の覚えを捨てる (drop_caches の 2: Linux の dcache の shrink)。「ない」の覚えはみな。inode の
    /// 覚えは、ほかにだれも持っていない (開いた口、cwd、マウントがない) もので、その下の覚えも捨てたもの
    /// 同じファイルに書くのは 1 人ずつ (答えを待って眠るあいだも): O_APPEND の終わりと、ページの一部を書く前の READ が、ほかの人の
    /// 書いたものとまざらないように
    fn write_lock(&self) -> Result<Writing<'_>, i64> {
        while self.writing.get() {
            crate::proc::sleep_killable(&self.writing as *const _ as usize)?;
        }
        self.writing.set(true);
        Ok(Writing(self))
    }

    fn prune(&self) {
        // 下のものから (深い木でカーネルのスタックがあふれないように、親を先に並べてからうしろから)
        let mut all: Vec<Rc<Node>> = self.st.borrow().entries.values().filter_map(|e| e.0.clone()).collect();
        let mut i = 0;
        while i < all.len() {
            let kids: Vec<_> = all[i].st.borrow().entries.values().filter_map(|e| e.0.clone()).collect();
            all.extend(kids);
            i += 1;
        }
        while let Some(k) = all.pop() {
            k.prune_own();
        }
        self.prune_own();
    }

    fn prune_own(&self) {
        let gone: Vec<_> = {
            let mut st = self.st.borrow_mut();
            let names: Vec<String> = st
                .entries
                .iter()
                .filter(|(_, (n, _, _))| n.as_ref().is_none_or(|n| Rc::strong_count(n) == 1 && n.st.borrow().entries.is_empty()))
                .map(|(k, _)| k.clone())
                .collect();
            names.iter().filter_map(|k| st.entries.remove(k)).collect()
        };
        drop(gone);
    }

    /// 覚えている名前 (期限のあいだ。force なら覚えていても見なおす) か LOOKUP (Linux の fuse_lookup と
    /// fuse_dentry_revalidate)
    fn lookup_in(&self, name: &str, force: bool) -> Result<InodeRef, i64> {
        if name.len() > self.conn.name_max() {
            return Err(-ENAMETOOLONG);
        }
        // 覚えた世代は LOOKUP を送る前のもの (答えを待つあいだの INC_EPOCH でも古くなる: Linux の fuse_lookup)
        let epoch = self.conn.epoch();
        let (old, hit, stale) = match self.st.borrow().entries.get(name) {
            Some((n, t, ep)) => (n.clone(), fresh(*t) && !force, *ep < epoch),
            None => (None, false, false),
        };
        // 前の世代の覚え (サーバーの INC_EPOCH の前) は見なおさずに捨て、LOOKUP しなおす (Linux の fuse_dentry_revalidate
        // は invalid: d_invalidate で、使われていない下の覚えと inode も捨てる)
        let (old, hit) = if stale {
            drop(old);
            let gone = self.st.borrow_mut().entries.remove(name);
            drop(gone);
            (None, false)
        } else {
            (old, hit)
        };
        // 覚えている名前。READDIRPLUS で覚えた inode をはじめて使ったら、このディレクトリの次の読みも READDIRPLUS に
        // (Linux の fuse_dentry_revalidate の FUSE_I_INIT_RDPLUS)
        if hit {
            let n = old.ok_or(-ENOENT)?;
            if core::mem::take(&mut n.st.borrow_mut().init_rdplus) {
                self.st.borrow_mut().advise_rdplus = true;
            }
            return Ok(n);
        }
        // 期限の切れた inode の覚え (Linux の fuse_dentry_revalidate): LOOKUP して、同じ nodeid なら覚えなおす (nlookup を
        // 足す)。ちがう nodeid ならそれを忘れてもらい (FORGET)、しくじり (EINTR と ENOMEM のほか) や「ない」とともに、
        // 覚えを捨てて LOOKUP しなおす。「ない」の覚えは、いつも LOOKUP しなおす
        if let Some(old) = old {
            match self.conn.request(LOOKUP, self.nodeid, &[&cname(name)], 128, false, How::Normal) {
                Err(e) if e == -EINTR || e == -ENOMEM => return Err(e),
                Ok(o) if u64_at(&o, 0) == old.nodeid => {
                    old.nlookup.set(old.nlookup.get() + 1);
                    let attr = &o[40..128];
                    if !invalid_attr(attr) && (u32_at(attr, 60) ^ old.meta().mode) & S_IFMT == 0 {
                        old.forget_acls();
                        old.set_attr(attr, u64_at(&o, 24), u32_at(&o, 36));
                        if let Some(e) = self.st.borrow_mut().entries.get_mut(name) {
                            e.1 = until(u64_at(&o, 16), u32_at(&o, 32));
                        }
                        return Ok(old);
                    }
                }
                Ok(o) if u64_at(&o, 0) != 0 => self.conn.queue_forget(u64_at(&o, 0), 1),
                _ => {}
            }
            let gone = self.st.borrow_mut().entries.remove(name);
            drop(gone);
        }
        let o = match self.conn.request(LOOKUP, self.nodeid, &[&cname(name)], 128, false, How::Normal) {
            Ok(o) => o,
            Err(e) => {
                let gone = self.st.borrow_mut().entries.remove(name);
                drop(gone);
                return Err(e);
            }
        };
        let nodeid = u64_at(&o, 0);
        let ev = until(u64_at(&o, 16), u32_at(&o, 32));
        // nodeid 0 は「ない」を期限のあいだ覚える
        if nodeid == 0 {
            self.remember_at(name, None, ev, epoch);
            return Err(-ENOENT);
        }
        // 根は名前にならない (Linux の fuse_lookup も EIO)
        let attr = &o[40..128];
        if invalid_attr(attr) || nodeid == ROOT_ID {
            return Err(-EIO);
        }
        let n = self.conn.iget(nodeid, attr, u64_at(&o, 24), u32_at(&o, 36));
        self.remember_at(name, Some(n.clone()), ev, epoch);
        // LOOKUP で名前を知ったので、次の読みは READDIRPLUS に (Linux の fuse_lookup の fuse_advise_use_readdirplus)
        self.st.borrow_mut().advise_rdplus = true;
        Ok(n)
    }

    /// READDIRPLUS の 1 つ (entry_out と名前) を覚える (Linux の fuse_direntplus_link)。nodeid 0 と . と .. は何もしない。
    /// 覚えている inode と nodeid と種類が同じなら、知らせた数を足して属性と期限を新しく、ほかは iget で置きかえる。
    /// 根の nodeid、おかしな属性、名前の中の NUL は EIO (呼ぶ人がすぐに FORGET で返す)
    fn link_plus(&self, name: &[u8], o: &[u8]) -> Result<(), i64> {
        let nodeid = u64_at(o, 0);
        if nodeid == 0 || name == b"." || name == b".." {
            return Ok(());
        }
        let attr = &o[40..128];
        if nodeid == ROOT_ID || invalid_attr(attr) || name.contains(&0) {
            return Err(-EIO);
        }
        let name = core::str::from_utf8(name).map_err(|_| -EIO)?;
        let old = self.st.borrow().entries.get(name).and_then(|e| e.0.clone());
        let n = match old {
            Some(n) if n.nodeid == nodeid && (u32_at(attr, 60) ^ n.meta().mode) & S_IFMT == 0 => {
                n.nlookup.set(n.nlookup.get() + 1);
                n.set_attr(attr, u64_at(o, 24), u32_at(o, 36));
                n
            }
            _ => self.conn.iget(nodeid, attr, u64_at(o, 24), u32_at(o, 36)),
        };
        if self.conn.st.borrow().rdplus_auto {
            n.st.borrow_mut().init_rdplus = true;
        }
        self.remember(name, Some(n), until(u64_at(o, 16), u32_at(o, 32)));
        Ok(())
    }

    /// 覚えられなかった READDIRPLUS の 1 つを、すぐに FORGET 1 で返す (Linux の fuse_force_forget: 答えのない force の
    /// 要求として並べ、サーバーが読むまで待つ。しくじりは見ない)
    fn force_forget(&self, nodeid: u64) {
        if let Ok(r) = self.conn.make(FORGET, nodeid, &[&1u64.to_le_bytes()], 0, false, How::Force, None) {
            self.conn.queue(r.clone());
            let _ = self.conn.wait(&r, true);
        }
    }

    /// READDIRPLUS を使うか (Linux の fuse_use_readdirplus): サーバーが DO_READDIRPLUS なら。READDIRPLUS_AUTO なら、
    /// すすめられたとき (advise_rdplus。見たら消す) と、はじめから読むときだけ
    fn use_readdirplus(&self, pos: u64) -> bool {
        let (plus, auto) = {
            let st = self.conn.st.borrow();
            (st.rdplus, st.rdplus_auto)
        };
        plus && (!auto || core::mem::take(&mut self.st.borrow_mut().advise_rdplus) || pos == 0)
    }

    /// 名前を作る要求の答え (entry_out) から inode を作り、名前を覚える (Linux の create_new_entry)
    fn new_entry(&self, name: &str, o: &[u8], ty: u32) -> Result<Rc<Node>, i64> {
        let nodeid = u64_at(o, 0);
        let attr = &o[40..128];
        if nodeid == 0 || nodeid == ROOT_ID || invalid_attr(attr) || (u32_at(attr, 60) & S_IFMT) != ty {
            return Err(-EIO);
        }
        let n = self.conn.iget(nodeid, attr, u64_at(o, 24), u32_at(o, 36));
        self.stale();
        self.remember(name, Some(n.clone()), until(u64_at(o, 16), u32_at(o, 32)));
        Ok(n)
    }

    /// 名前の覚えを置く。期限が切れても、見なおすか drop_caches で捨てるまで残す (Linux の fuse_dentry_delete は
    /// delete_stale (virtio-fs) のときだけ)。前の覚えは borrow を返してから捨てる (inode を捨てると FORGET を送る)
    fn remember(&self, name: &str, n: Option<Rc<Node>>, t: u64) {
        self.remember_at(name, n, t, self.conn.epoch());
    }

    fn remember_at(&self, name: &str, n: Option<Rc<Node>>, t: u64, epoch: u64) {
        let gone = self.st.borrow_mut().entries.insert(name.into(), (n, t, epoch));
        drop(gone);
    }

    fn mk(&self, op: u32, name: &str, args: &[&[u8]], ty: u32) -> Result<InodeRef, i64> {
        let o = self.conn.request(op, self.nodeid, args, 128, false, How::Normal)?;
        self.new_entry(name, &o, ty).map(|n| n as InodeRef)
    }

    /// RENAME、flags があれば RENAME2 (Linux の fuse_rename2: 7.23 から。サーバーが知らなければ (ENOSYS) 二度と聞かずに EINVAL)
    fn rename2(&self, old: &str, newdir: &InodeRef, new: &str, flags: u32) -> Result<(), i64> {
        let nd = newdir.as_any().downcast_ref::<Node>().map(|n| n.rc()).or_else(|| newdir.as_any().downcast_ref::<Handle>().map(|h| h.node.clone())).ok_or(-vfs::EXDEV)?;
        let mut a = Vec::with_capacity(16);
        put64(&mut a, nd.nodeid);
        if flags != 0 {
            let st = self.conn.st.borrow();
            if st.no_rename2 || st.minor < 23 {
                return Err(crate::why::inval());
            }
            put32(&mut a, flags);
            put32(&mut a, 0);
        }
        let r = self.conn.request(if flags != 0 { RENAME2 } else { RENAME }, self.nodeid, &[&a, &cname(old), &cname(new)], 0, false, How::Normal);
        match r {
            Err(e) if e == -ENOSYS && flags != 0 => {
                self.conn.st.borrow_mut().no_rename2 = true;
                return Err(crate::why::inval());
            }
            r => r?,
        };
        // 覚えた名前は新しい名前へ動かす (Linux の d_move と d_exchange: 期限もそのまま)。上書きされた inode は捨てる
        let take = |n: &Node, name: &str| {
            let mut st = n.st.borrow_mut();
            st.attr_until = 0;
            st.entries.remove(name)
        };
        let (moved, there) = (take(self, old), take(&nd, new));
        self.stale();
        for (n, _, _) in [&moved, &there].into_iter().flatten() {
            if let Some(n) = n {
                n.stale();
            }
        }
        if let Some(e @ (Some(_), _, _)) = moved {
            nd.st.borrow_mut().entries.insert(new.into(), e);
        }
        if flags & RENAME_EXCHANGE != 0
            && let Some(e @ (Some(_), _, _)) = there
        {
            self.st.borrow_mut().entries.insert(old.into(), e);
        }
        Ok(())
    }

    /// CREATE (Linux の fuse_create_open): O_CREAT のふつうのファイルを作って開く。答えは entry_out と open_out。ENOSYS なら
    /// 二度と聞かず、Ok(None) (MKNOD と OPEN で)。EEXIST なら覚えた名前を捨てる。答えがふつうのファイルでないなどは EIO
    /// (開いた fh は返さない: Linux と同じ)
    fn create_file(&self, name: &str, mode: u32, flags: u32) -> Result<Option<(InodeRef, InodeRef)>, i64> {
        let umask = crate::proc::current().files().umask;
        // O_EXCL なら O_TRUNC は送らない (Linux の lookup_open)
        let trunc = if flags & O_EXCL != 0 { O_TRUNC } else { 0 };
        let flags = (flags & !(O_NOCTTY | O_CLOEXEC | trunc)) | O_LARGEFILE;
        let poll = PollWait::new(self.conn.next_kh());
        let mut a = Vec::with_capacity(16);
        put32(&mut a, flags);
        put32(&mut a, S_IFREG | (mode & 0o7777 & !umask));
        put32(&mut a, umask);
        put32(&mut a, 0);
        let o = match self.conn.request(CREATE, self.nodeid, &[&a, &cname(name)], 144, false, How::Normal) {
            Ok(o) => o,
            Err(e) if e == -ENOSYS => {
                self.conn.set_no(NO_CREATE);
                return Ok(None);
            }
            Err(e) => {
                if e == -EEXIST {
                    let gone = self.st.borrow_mut().entries.remove(name);
                    drop(gone);
                }
                return Err(e);
            }
        };
        let n = self.new_entry(name, &o, S_IFREG)?;
        let (fh, open_flags) = (u64_at(&o, 128), u32_at(&o, 136));
        if open_flags & FOPEN_KEEP_CACHE == 0 {
            n.invalidate();
        }
        let flags = flags & !(O_CREAT | O_EXCL | O_TRUNC);
        let h = Rc::new(Handle { node: n.clone(), fh, flags, open_flags, dir: false, no_release: false, poll, ra: Cell::new(Ra::new(n.conn.ra_pages())) });
        n.link_write(fh, flags);
        Ok(Some((n as InodeRef, h as InodeRef)))
    }

    /// SETATTR (Linux の fuse_do_setattr)。答えの属性を覚える。書き戻しのキャッシュのふつうのファイルは、mode、持ち主、
    /// 時刻を変える前に書いたものを書き出し、ctime もいまのものを送って覚える (更新時刻を変えるならそれも)
    fn setattr(&self, valid: u32, fh: Option<u64>, f: impl FnOnce(&mut [u8])) -> Result<(), i64> {
        let wb = self.wb();
        if wb && valid & (FATTR_MODE | FATTR_UID | FATTR_GID | FATTR_ATIME | FATTR_MTIME) != 0 {
            self.write_back(How::Normal)?;
        }
        let now = crate::timer::stamp_ns();
        let valid = valid | if wb { FATTR_CTIME } else { 0 };
        let mut mtime = None;
        let o = self.setattr_req(valid, fh, |a| {
            if wb {
                put_time(a, 48, 64, now);
            }
            f(a);
            if valid & FATTR_MTIME != 0 {
                mtime = Some(u64_at(a, 40) * 1_000_000_000 + u32_at(a, 60) as u64);
            }
        })?;
        self.set_attr(&o[16..104], u64_at(&o, 0), u32_at(&o, 8));
        if wb {
            let mut st = self.st.borrow_mut();
            st.meta.ctime = now;
            if let Some(t) = mtime {
                st.meta.mtime = t;
            }
        }
        Ok(())
    }

    /// SETATTR を送って答え (attr_out) を返す (属性はまだ覚えない)
    fn setattr_req(&self, valid: u32, fh: Option<u64>, f: impl FnOnce(&mut [u8])) -> Result<Vec<u8>, i64> {
        let mut a = alloc::vec![0u8; 88];
        let valid = valid | if fh.is_some() { FATTR_FH } else { 0 };
        a[0..4].copy_from_slice(&valid.to_le_bytes());
        a[8..16].copy_from_slice(&fh.unwrap_or(0).to_le_bytes());
        f(&mut a);
        let o = self.conn.request(SETATTR, self.nodeid, &[&a], 104, false, How::Normal)?;
        let attr = &o[16..104];
        if invalid_attr(attr) || (u32_at(attr, 60) ^ self.meta().mode) & S_IFMT != 0 {
            return Err(-EIO);
        }
        // サーバーが ACL も変えたかもしれない (Linux の fuse_setattr)
        if self.conn.st.borrow().posix_acl {
            self.forget_acls();
        }
        Ok(o)
    }

    /// 切りつめ。書き戻しのキャッシュのふつうのファイルは (Linux の fuse_do_setattr の is_wb_truncate)、SIZE、LOCKOWNER
    /// と、ftruncate か大きさが変わるなら MTIME と CTIME (いまの時刻: カーネルのものを信じる) を送り、大きさは答えのものに。
    /// それから汚れたページを書き出して (fuse_launder_folio: 新しい終わりまで) キャッシュを捨てる
    fn truncate_fh(&self, len: usize, fh: Option<u64>) -> Result<(), i64> {
        if !self.wb() {
            self.setattr(FATTR_SIZE, fh, |a| a[16..24].copy_from_slice(&(len as u64).to_le_bytes()))?;
            self.st.borrow_mut().drop_pages();
            return Ok(());
        }
        let now = crate::timer::stamp_ns();
        let times = fh.is_some() || len as u64 != self.meta().size;
        let valid = FATTR_SIZE | FATTR_LOCKOWNER | if times { FATTR_MTIME | FATTR_CTIME } else { 0 };
        let o = self.setattr_req(valid, fh, |a| {
            a[16..24].copy_from_slice(&(len as u64).to_le_bytes());
            if times {
                put_time(a, 40, 60, now);
                put_time(a, 48, 64, now);
            }
        })?;
        self.set_attr(&o[16..104], u64_at(&o, 0), u32_at(&o, 8));
        let size = u64_at(&o[16..104], 8);
        {
            let mut st = self.st.borrow_mut();
            st.meta.size = size;
            if times {
                st.meta.mtime = now;
                st.meta.ctime = now;
            }
            // 新しい終わりの先は捨て、終わりのページの先は 0 に (truncate_pagecache)
            let last = size.div_ceil(PAGE as u64);
            st.dirty.retain(|&p| p < last);
            if size % PAGE as u64 != 0
                && let Some(p) = st.pages.get_mut(&(size / PAGE as u64))
            {
                p[(size % PAGE as u64) as usize..].fill(0);
            }
        }
        let _ = crate::vm::write_back_file(self.id());
        let _ = self.write_dirty();
        self.st.borrow_mut().drop_pages();
        Ok(())
    }

    /// 書き戻しのキャッシュのふつうのファイル (Linux の fuse_get_cache_mask が 0 でない)
    fn wb(&self) -> bool {
        self.conn.wb() && self.meta().mode & S_IFMT == S_IFREG
    }

    /// 書ける口が開いた (書き戻しのキャッシュ: Linux の fuse_link_write_file)
    fn link_write(&self, fh: u64, flags: u32) {
        if flags & 3 != 0 && self.wb() {
            self.st.borrow_mut().wfh.push(fh);
        }
    }

    /// 汚れた (書き出すものがある) 印の時刻
    fn mark_dirtied(st: &mut NodeSt) {
        if st.dirtied.is_none() {
            st.dirtied = Some(crate::timer::ticks());
        }
    }

    /// 書き戻しのキャッシュに書く (Linux の fuse_cache_write_iter の writeback と iomap_file_buffered_write)。覚えが古ければ
    /// 先に大きさと mode を聞きなおし (fuse_update_attributes)、更新時刻をいまに (あとで SETATTR)。ページに書いて汚れの印
    /// (WRITE はあとで: fsync、close、msync、sync、ときどき)。キャッシュにないページの一部だけなら、ファイルの終わりより前の
    /// ページはそのページを READ して (fuse_iomap_read_folio_range)、先は 0 から。大きさはカーネルのものを伸ばす
    fn write_cached(&self, fh: u64, flags: u32, off: usize, buf: &[u8]) -> Result<usize, i64> {
        if !fresh(self.st.borrow().attr_until) {
            self.do_getattr(Some(fh))?;
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let id = self.id();
        {
            let mut st = self.st.borrow_mut();
            let now = crate::timer::stamp_ns();
            st.meta.mtime = now;
            st.meta.ctime = now;
            st.times_dirty = true;
            Self::mark_dirtied(&mut st);
            // ファイルの終わりより先から書くなら、終わりのページの終わりの先は 0 (truncate_pagecache_range)
            let old = st.meta.size as usize;
            if off > old
                && old % PAGE != 0
                && let Some(p) = st.pages.get_mut(&((old / PAGE) as u64))
            {
                let end = (off - old / PAGE * PAGE).min(PAGE);
                p[old % PAGE..end].fill(0);
            }
        }
        let mut done = 0;
        while done < buf.len() {
            let pos = off + done;
            let (pg, at) = ((pos / PAGE) as u64, pos % PAGE);
            let n = (PAGE - at).min(buf.len() - done);
            let have = {
                let st = self.st.borrow();
                st.pages.contains_key(&pg) && !st.notup.contains(&pg)
            };
            if !have {
                let mut p = alloc::vec![0u8; PAGE];
                let own = crate::vm::with_own_page(id, pg as usize, |o| p.copy_from_slice(o)).is_some();
                if !own && n < PAGE && (pg as usize) * PAGE < self.meta().size as usize {
                    match self.read_req(fh, flags, pg as usize * PAGE, PAGE) {
                        Ok(o) => {
                            let k = o.len().min(PAGE);
                            p[..k].copy_from_slice(&o[..k]);
                        }
                        Err(e) if done == 0 => return Err(e),
                        Err(_) => break,
                    }
                }
                let mut st = self.st.borrow_mut();
                st.pages.insert(pg, p);
                st.notup.remove(&pg);
            }
            let src = &buf[done..done + n];
            crate::vm::with_own_page(id, pg as usize, |o| o[at..at + n].copy_from_slice(src));
            let mut st = self.st.borrow_mut();
            if let Some(p) = st.pages.get_mut(&pg) {
                p[at..at + n].copy_from_slice(src);
            }
            st.dirty.insert(pg);
            if (pos + n) as u64 > st.meta.size {
                st.meta.size = (pos + n) as u64;
            }
            done += n;
        }
        if self.st.borrow().dirty.len() >= DIRTY_MAX {
            let _ = self.write_dirty();
        }
        Ok(done)
    }

    /// 書き戻しのキャッシュの汚れたページを書き出す (Linux の fuse_writepages: WRITE_CACHE の WRITE を、続いたページを
    /// max_pages と max_write までまとめて、ファイルの終わりまで。fh は書ける口のいちばん新しいもの: fuse_write_file_get)。
    /// 書けなかったものは汚れたままに (切れたら捨てる)。同じファイルを書き出すのは 1 人ずつ: あとから来た人は、前の人の WRITE の答えを待って
    /// から帰る (fsync の約束。Linux の fuse_sync_writes)。同じページの 2 つの WRITE も、ならばない
    fn write_dirty(&self) -> Result<(), i64> {
        let id = self.id();
        crate::cuts::written(|w| w == id, true);
        let turn = crate::cuts::Cutting::writing(id, 0, usize::MAX, true);
        turn.as_ref().map(|t| t.walked());
        let Some(fh) = self.st.borrow().wfh.last().copied() else { return Ok(()) };
        let (_, max_write, max_pages) = self.conn.limits();
        let most = max_pages.min(max_write / PAGE).max(1) as u64;
        loop {
            let (first, n) = {
                let mut st = self.st.borrow_mut();
                let Some(&first) = st.dirty.iter().next() else { break };
                let mut n = 1;
                while n < most && st.dirty.contains(&(first + n)) {
                    n += 1;
                }
                for p in first..first + n {
                    st.dirty.remove(&p);
                }
                (first, n)
            };
            let size = self.meta().size as usize;
            let off = first as usize * PAGE;
            if off >= size {
                continue;
            }
            let len = (size - off).min(n as usize * PAGE);
            let mut buf = alloc::vec![0u8; len];
            for (i, dst) in buf.chunks_mut(PAGE).enumerate() {
                let pg = first + i as u64;
                let k = dst.len();
                if crate::vm::with_own_page(id, pg as usize, |o| dst.copy_from_slice(&o[..k])).is_none()
                    && let Some(p) = self.st.borrow().pages.get(&pg)
                {
                    dst.copy_from_slice(&p[..k]);
                }
            }
            if let Err(e) = self.write_cache_page(fh, off, &buf) {
                if e != -ENOTCONN && e != -ECONNABORTED {
                    self.st.borrow_mut().dirty.extend(first..first + n);
                }
                return Err(e);
            }
        }
        Ok(())
    }

    /// 更新時刻を送る (Linux の fuse_write_inode と fuse_flush_times: SETATTR の MTIME と、7.23 からは CTIME。書ける口が
    /// あればその FH)。答えの属性は使わない
    fn flush_times(&self, how: How) -> Result<(), i64> {
        let (mt, ct, fh) = {
            let mut st = self.st.borrow_mut();
            if !core::mem::take(&mut st.times_dirty) {
                return Ok(());
            }
            (st.meta.mtime, st.meta.ctime, st.wfh.last().copied())
        };
        let mut valid = FATTR_MTIME;
        if self.conn.st.borrow().minor >= 23 {
            valid |= FATTR_CTIME;
        }
        let mut a = alloc::vec![0u8; 88];
        if let Some(fh) = fh {
            valid |= FATTR_FH;
            a[8..16].copy_from_slice(&fh.to_le_bytes());
        }
        a[0..4].copy_from_slice(&valid.to_le_bytes());
        put_time(&mut a, 40, 60, mt);
        put_time(&mut a, 48, 64, ct);
        self.conn.request(SETATTR, self.nodeid, &[&a], 104, false, how).map(|_| ())
    }

    /// 書き戻しのキャッシュの汚れたページと時刻を書き出す (Linux の write_inode_now: 写しで書いたページ、write で書いた
    /// ページ、それから write_inode)。how は SETATTR の送り手
    fn write_back(&self, how: How) -> Result<(), i64> {
        let mut err = crate::vm::write_back_file(self.id()).err();
        if let Err(e) = self.write_dirty() {
            err.get_or_insert(e);
        }
        if let Err(e) = self.flush_times(how) {
            err.get_or_insert(e);
        }
        let mut st = self.st.borrow_mut();
        if st.dirty.is_empty() && !st.times_dirty {
            st.dirtied = None;
        }
        err.map_or(Ok(()), Err)
    }

    /// 書ける口の最後のものが閉じた (眠れないところかもしれないので、汚れたページと時刻の WRITE と SETATTR を待たずに
    /// 並べる: Linux の fuse_release の write_inode_now)
    fn queue_write_back(&self, fh: u64) {
        let (_, max_write, max_pages) = self.conn.limits();
        let most = (max_pages.min(max_write / PAGE).max(1)) as u64;
        let size = self.meta().size as usize;
        let id = self.id();
        let (dirty, times) = {
            let mut st = self.st.borrow_mut();
            st.dirtied = None;
            (core::mem::take(&mut st.dirty), core::mem::take(&mut st.times_dirty))
        };
        let pages: Vec<u64> = dirty.into_iter().collect();
        let mut i = 0;
        while i < pages.len() {
            let first = pages[i];
            let mut n = 1;
            while i + (n as usize) < pages.len() && n < most && pages[i + n as usize] == first + n {
                n += 1;
            }
            i += n as usize;
            let off = first as usize * PAGE;
            if off >= size {
                continue;
            }
            let len = (size - off).min(n as usize * PAGE);
            let mut buf = alloc::vec![0u8; len];
            for (j, dst) in buf.chunks_mut(PAGE).enumerate() {
                let pg = first + j as u64;
                let k = dst.len();
                if crate::vm::with_own_page(id, pg as usize, |o| dst.copy_from_slice(&o[..k])).is_none()
                    && let Some(p) = self.st.borrow().pages.get(&pg)
                {
                    dst.copy_from_slice(&p[..k]);
                }
            }
            let mut a = Vec::with_capacity(40);
            put64(&mut a, fh);
            put64(&mut a, off as u64);
            put32(&mut a, len as u32);
            put32(&mut a, WRITE_CACHE);
            put64(&mut a, 0);
            put32(&mut a, 0);
            put32(&mut a, 0);
            if let Ok(r) = self.conn.make(WRITE, self.nodeid, &[&a, &buf], 8, false, How::NoCreds, Some(ignore_end)) {
                self.conn.queue(r);
            }
        }
        if times {
            let (mt, ct) = {
                let st = self.st.borrow();
                (st.meta.mtime, st.meta.ctime)
            };
            let mut valid = FATTR_MTIME | FATTR_FH;
            if self.conn.st.borrow().minor >= 23 {
                valid |= FATTR_CTIME;
            }
            let mut a = alloc::vec![0u8; 88];
            a[0..4].copy_from_slice(&valid.to_le_bytes());
            a[8..16].copy_from_slice(&fh.to_le_bytes());
            put_time(&mut a, 40, 60, mt);
            put_time(&mut a, 48, 64, ct);
            if let Ok(r) = self.conn.make(SETATTR, self.nodeid, &[&a], 104, false, How::NoCreds, Some(ignore_end)) {
                self.conn.queue(r);
            }
        }
    }

    fn read_req(&self, fh: u64, flags: u32, off: usize, size: usize) -> Result<Vec<u8>, i64> {
        let mut a = Vec::with_capacity(40);
        put64(&mut a, fh);
        put64(&mut a, off as u64);
        put32(&mut a, size as u32);
        put32(&mut a, 0);
        put64(&mut a, 0);
        put32(&mut a, flags);
        put32(&mut a, 0);
        self.conn.request(READ, self.nodeid, &[&a], size, true, How::Normal)
    }

    /// ページのキャッシュから読む (Linux の filemap_read と filemap_get_pages): 続いてキャッシュにあるページを、書きかけか
    /// 先読みの印のページまで。なければ先読み (sync_ra)。終わりが印のページなら次の先読み (async_ra)、書きかけならそのページ
    /// だけ READ (前にほかのページがあれば、そこまでを先に)。ファイルの終わりより先は読まない。前の読みの終わりを覚える
    /// (prev_pos: 続けて読んでいるかを見る)
    fn cached_read(&self, fh: u64, flags: u32, ra: &Cell<Ra>, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut r = ra.get();
        let want = off + buf.len();
        let last_index = want.div_ceil(PAGE) as u64;
        let mut pos = off;
        let mut last_pos = r.prev_pos;
        let mut err = None;
        while pos < want && pos < self.meta().size as usize {
            let index = (pos / PAGE) as u64;
            let mut n = self.read_batch(index, last_index);
            if n == 0 {
                self.sync_ra(fh, flags, &mut r, index, last_index - index);
                n = self.read_batch(index, last_index);
            }
            if n == 0 {
                // 先読みで入らなかった (Linux の filemap_create_folio)
                if let Err(e) = self.read_pages(fh, flags, index, 1) {
                    err = Some(e);
                    break;
                }
                n = 1;
            }
            let last = index + n - 1;
            if self.marked(last) {
                self.async_ra(fh, flags, &mut r, last, last_index - last);
            }
            if self.st.borrow().notup.contains(&last) {
                if n > 1 {
                    n -= 1;
                } else if let Err(e) = self.read_pages(fh, flags, last, 1) {
                    err = Some(e);
                    break;
                }
            }
            let end = want.min(self.meta().size as usize);
            for pg in index..index + n {
                if pos >= end {
                    break;
                }
                let at = pos % PAGE;
                let k = (PAGE - at).min(end - pos);
                // そのあいだに捨てられたら、そこから読みなおす
                if !self.copy_page(pg, at, &mut buf[pos - off..pos - off + k]) {
                    break;
                }
                pos += k;
                last_pos = pos as u64;
            }
        }
        r.prev_pos = last_pos;
        ra.set(r);
        match err {
            Some(e) if pos == off => Err(e),
            _ => Ok(pos - off),
        }
    }

    /// index から続いてキャッシュにあるページの数 (Linux の filemap_get_read_batch: last_index の前まで。書きかけか
    /// 先読みの印のページは入れて止まる)
    fn read_batch(&self, index: u64, last_index: u64) -> u64 {
        let st = self.st.borrow();
        let mut n = 0;
        while index + n < last_index && st.present(index + n) {
            n += 1;
            if st.notup.contains(&(index + n - 1)) || st.ra_mark.contains(&(index + n - 1)) {
                break;
            }
        }
        n
    }

    fn marked(&self, pg: u64) -> bool {
        self.st.borrow().ra_mark.contains(&pg)
    }

    /// キャッシュのページ pg の at からを dst へ (共有で写しているページがあればそちら: 写しで書いて、まだ書き出して
    /// いないものも見える。Linux はページのキャッシュが 1 つ)。ページがなければ false
    fn copy_page(&self, pg: u64, at: usize, dst: &mut [u8]) -> bool {
        let n = dst.len();
        if crate::vm::with_own_page(self.id(), pg as usize, |p| dst.copy_from_slice(&p[at..at + n])).is_some() {
            return true;
        }
        let st = self.st.borrow();
        let Some(page) = st.pages.get(&pg) else { return false };
        dst.copy_from_slice(&page[at..at + n]);
        true
    }

    /// 写したところのフォルトで読む (Linux の filemap_fault)。FOPEN_DIRECT_IO の口でもページのキャッシュで (Linux の
    /// fuse_file_mmap の MAP_PRIVATE は generic_file_mmap)。キャッシュにあれば先読みの印を見て (do_async_mmap_readahead)、
    /// なければ read-around (do_sync_mmap_readahead: ra_pages のまどをフォルトのページをまん中に、のこり 1/4 のところに
    /// 印。キャッシュになかったフォルトが MMAP_LOTSAMISS より多くなったらしない)。hint は写しの知らせ: MADV_RANDOM は
    /// 先読みしない、MADV_SEQUENTIAL はふつうの先読み (sync_ra)、実行の写しは 16 ページにそろえたまどを写しの中で
    /// (どちらも mmap_miss は数えない)。書きかけと読めなかったページは、そのページだけ READ
    fn fault_read(&self, fh: u64, flags: u32, ra: &Cell<Ra>, hint: &vfs::FaultRa, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        let size = self.meta().size as usize;
        if off >= size || buf.is_empty() {
            return Ok(0);
        }
        let pg = (off / PAGE) as u64;
        let mut r = ra.get();
        let ra_pages = r.ra_pages;
        if self.st.borrow().present(pg) {
            // do_async_mmap_readahead
            if !hint.rand && ra_pages != 0 {
                if !hint.seq && !hint.exec {
                    r.mmap_miss = r.mmap_miss.saturating_sub(1);
                }
                if self.marked(pg) {
                    self.async_ra(fh, flags, &mut r, pg, ra_pages);
                }
            }
        } else if (!hint.rand || hint.exec) && ra_pages != 0 {
            // do_sync_mmap_readahead: MADV_SEQUENTIAL はふつうの先読み、実行の写しは 64 KiB (arm64 の exec_folio_order)
            // にそろえた ra_pages のまどを写しの中で (印なし)
            if hint.seq {
                self.sync_ra(fh, flags, &mut r, pg, ra_pages);
            } else {
                if !hint.exec && r.mmap_miss < MMAP_LOTSAMISS * 10 {
                    r.mmap_miss += 1;
                }
                if hint.exec {
                    const EXEC_PAGES: u64 = 16;
                    r.start = (pg & !(EXEC_PAGES - 1)).max(hint.first);
                    let end = (r.start + ra_pages).next_multiple_of(EXEC_PAGES).min(hint.end);
                    r.size = end.saturating_sub(r.start);
                    r.async_size = 0;
                    self.do_ra(fh, flags, r.start, r.size, 0);
                } else if r.mmap_miss <= MMAP_LOTSAMISS {
                    r.start = pg.saturating_sub(ra_pages / 2);
                    r.size = ra_pages;
                    r.async_size = ra_pages / 4;
                    self.do_ra(fh, flags, r.start, r.size, r.async_size);
                }
            }
        }
        ra.set(r);
        if !self.st.borrow().pages.contains_key(&pg) {
            self.read_pages(fh, flags, pg, 1)?;
        }
        let at = off % PAGE;
        let n = buf.len().min(PAGE - at).min(size - off);
        if !self.copy_page(pg, at, &mut buf[..n]) {
            return Err(-EIO);
        }
        Ok(n)
    }

    /// 先読みのまどのいちばん大きいもの (Linux の ractl_max_pages: 頼んだ分が ra_pages より多ければ io_pages (max_pages)
    /// まで)
    fn ra_max(&self, r: &Ra, req: u64) -> u64 {
        let io = self.conn.limits().2 as u64;
        if req > r.ra_pages && io > r.ra_pages { req.min(io) } else { r.ra_pages }
    }

    /// そこを先読み (Linux の force_page_cache_ra: fadvise の WILLNEED と RANDOM、ra_pages が 0 のとき。io_pages
    /// (max_pages) か ra_pages の大きいほうまで、印なし。まどは変えない)
    fn force_ra(&self, fh: u64, flags: u32, r: &Ra, index: u64, nr: u64) {
        let max = (self.conn.limits().2 as u64).max(r.ra_pages);
        self.do_ra(fh, flags, index, nr.min(max), 0);
    }

    /// 読むページがキャッシュにない (Linux の page_cache_sync_ra): ファイルのはじめ、大きな読み、前の読みの続き (prev_pos)
    /// なら、はじめのまど (get_init_ra_size)。ほかは前に続いてキャッシュにあるページを数え、頼んだ分より少なければ頼んだ
    /// 分だけ読み (まどは変えない)、多ければそれだけ (はじめからみなあれば 2 倍) のまどで、印は 1 ページのこして
    fn sync_ra(&self, fh: u64, flags: u32, r: &mut Ra, index: u64, req: u64) {
        if r.ra_pages == 0 {
            return self.force_ra(fh, flags, r, index, 1);
        }
        if r.random {
            return self.force_ra(fh, flags, r, index, req);
        }
        let max = self.ra_max(r, req);
        let prev = r.prev_pos >> PAGE.trailing_zeros();
        if index == 0 || req > max || index.wrapping_sub(prev) <= 1 {
            r.start = index;
            r.size = init_ra_size(req, max);
            r.async_size = if r.size > req { r.size - req } else { r.size >> 1 };
        } else {
            let miss = self.prev_miss(index - 1, max);
            let mut contig = index.wrapping_sub(miss).wrapping_sub(1);
            if contig <= req {
                return self.do_ra(fh, flags, index, req, 0);
            }
            if miss == u64::MAX {
                contig *= 2;
            }
            r.start = index;
            r.size = (contig + req).min(max);
            r.async_size = 1;
        }
        self.do_ra(fh, flags, r.start, r.size, r.async_size);
    }

    /// 先読みの印のページに来た (Linux の page_cache_async_ra。印は消す): まどの印なら次のまど (大きくして)、ほかの口の
    /// 印なら、その先のキャッシュにないところから、あいだの分と頼んだ分をもとにしたまど。まどの終わりは 4 ページに
    /// そろえ (Linux の ra->order + 2。large folio はないので order はいつも 0 から)、みな先読みの分 (次の印はまどのはじめ)
    fn async_ra(&self, fh: u64, flags: u32, r: &mut Ra, index: u64, req: u64) {
        if r.ra_pages == 0 {
            return;
        }
        self.st.borrow_mut().ra_mark.remove(&index);
        let max = self.ra_max(r, req);
        if index == r.start.wrapping_add(r.size).wrapping_sub(r.async_size) {
            r.start += r.size;
            r.size = r.size.max(next_ra_size(r.size, max));
        } else {
            let start = self.next_miss(index + 1, max);
            if start == 0 || start - index > max {
                return;
            }
            r.start = start;
            r.size = next_ra_size(start - index + req, max);
        }
        let align = 1u64 << 2u32.min(max.trailing_zeros());
        let end = r.start + r.size;
        let aligned = end & !(align - 1);
        if aligned > r.start {
            r.size -= end - aligned;
        }
        r.async_size = r.size;
        self.do_ra(fh, flags, r.start, r.size, r.async_size);
    }

    /// index から前へ max_scan ページのうち、はじめのキャッシュにないページ (Linux の page_cache_prev_miss: なければ
    /// index - max_scan、0 より前は u64::MAX)
    fn prev_miss(&self, index: u64, max_scan: u64) -> u64 {
        let st = self.st.borrow();
        let mut i = index;
        for k in 0..max_scan {
            if k > 0 {
                if i == 0 {
                    return u64::MAX;
                }
                i -= 1;
            }
            if !st.present(i) {
                return i;
            }
        }
        i.wrapping_sub(1)
    }

    /// index から max_scan ページのうち、はじめのキャッシュにないページ (Linux の page_cache_next_miss: なければ
    /// index + max_scan)
    fn next_miss(&self, index: u64, max_scan: u64) -> u64 {
        let st = self.st.borrow();
        (index..index + max_scan).find(|&i| !st.present(i)).unwrap_or(index + max_scan)
    }

    /// index から nr ページを先読み (Linux の do_page_cache_ra と page_cache_ra_unbounded): ファイルの終わりのページまで
    /// (そこまでなら印はつけない)、キャッシュにあるページはとばし、続いたものを max_pages と max_read ずつ READ (Linux の
    /// fuse_readahead)。のこり lookahead ページのはじめのページに先読みの印。しくじった READ のページは書きかけに (読む
    /// ときにそのページだけ読みなおす: Linux は uptodate でない folio がのこる)
    fn do_ra(&self, fh: u64, flags: u32, index: u64, nr: u64, lookahead: u64) {
        let size = self.meta().size;
        if size == 0 || index > (size - 1) / PAGE as u64 {
            return;
        }
        let last = (size - 1) / PAGE as u64;
        let (mut nr, mut lookahead) = (nr, lookahead);
        if nr > last - index {
            nr = last - index + 1;
            lookahead = 0;
        }
        let mark = if lookahead <= nr { index + nr - lookahead } else { u64::MAX };
        let (max_read, _, max_pages) = self.conn.limits();
        let most = (max_read / PAGE).min(max_pages).max(1) as u64;
        let end = index + nr;
        let mut i = index;
        while i < end {
            if self.st.borrow().present(i) {
                i += 1;
                continue;
            }
            let mut n = 1;
            while i + n < end && !self.st.borrow().present(i + n) {
                n += 1;
            }
            if (i..i + n).contains(&mark) {
                self.st.borrow_mut().ra_mark.insert(mark);
            }
            let mut j = i;
            while j < i + n {
                let k = most.min(i + n - j);
                if self.read_pages(fh, flags, j, k).is_err() {
                    let mut st = self.st.borrow_mut();
                    st.notup.extend(j..j + k);
                }
                j += k;
            }
            i += n;
        }
    }

    /// ページ pg から n ページを 1 つの READ で読んで、キャッシュに
    fn read_pages(&self, fh: u64, flags: u32, pg: u64, n: u64) -> Result<(), i64> {
        let size = self.st.borrow().meta.size;
        let o = self.read_req(fh, flags, pg as usize * PAGE, n as usize * PAGE)?;
        let wb = self.wb();
        let mut st = self.st.borrow_mut();
        // 短い答えはファイルの終わり: 待っているあいだに大きさが変わっていなければ、そこまでに縮める (Linux の fuse_short_read)
        let end = pg * PAGE as u64 + o.len() as u64;
        if o.len() < n as usize * PAGE && !wb && st.meta.size == size && end < size {
            st.meta.size = end;
        }
        for i in 0..n as usize {
            let mut p = alloc::vec![0u8; PAGE];
            let from = (i * PAGE).min(o.len());
            let to = ((i + 1) * PAGE).min(o.len());
            p[..to - from].copy_from_slice(&o[from..to]);
            st.pages.insert(pg + i as u64, p);
            st.notup.remove(&(pg + i as u64));
        }
        st.atime_stale = true;
        Ok(())
    }

    /// FOPEN_DIRECT_IO: 頼まれた大きさで (max_read と max_pages ずつ。短い答えで終わり)
    fn direct_read(&self, fh: u64, flags: u32, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        let (max_read, _, max_pages) = self.conn.limits();
        let nmax = max_read.min(max_pages * PAGE).max(1);
        let mut done = 0;
        while done < buf.len() {
            let n = (buf.len() - done).min(nmax);
            let o = match self.read_req(fh, flags, off + done, n) {
                Ok(o) => o,
                Err(e) if done == 0 => return Err(e),
                Err(_) => break,
            };
            buf[done..done + o.len()].copy_from_slice(&o);
            done += o.len();
            if o.len() < n {
                break;
            }
        }
        self.st.borrow_mut().atime_stale = true;
        Ok(done)
    }

    /// 書く (WRITE を max_write と max_pages ずつ)。cached (FOPEN_DIRECT_IO でない口) なら、Linux の fuse_perform_write の
    /// ように書いたものをページのキャッシュにも: ページをみな書いたものはそのまま読めるページに、キャッシュにあるページは
    /// 書きこみ、ないページの一部は書きかけに。書けなかった (しくじった、短い) WRITE のページは書きかけに
    /// (ClearPageUptodate)。direct_io の口はそのところのキャッシュを捨てる
    fn write_fh(&self, fh: u64, flags: u32, off: usize, buf: &[u8], cached: bool) -> Result<usize, i64> {
        let (_, max_write, max_pages) = self.conn.limits();
        let nmax = max_write.min(max_pages * PAGE).max(1);
        let mut done = 0;
        // 書けなかった WRITE の (はじめ, おわり)
        let mut failed = None;
        while done < buf.len() {
            let n = (buf.len() - done).min(nmax);
            let mut a = Vec::with_capacity(40);
            put64(&mut a, fh);
            put64(&mut a, (off + done) as u64);
            put32(&mut a, n as u32);
            put32(&mut a, 0);
            put64(&mut a, 0);
            put32(&mut a, flags);
            put32(&mut a, 0);
            let r = self.conn.request(WRITE, self.nodeid, &[&a, &buf[done..done + n]], 8, false, How::Normal);
            let w = match r {
                Ok(o) => (u32_at(&o, 0) as usize).min(n),
                Err(e) => {
                    if cached {
                        self.not_uptodate(off + done, off + done + n);
                    }
                    if done == 0 {
                        return Err(e);
                    }
                    break;
                }
            };
            if w < n {
                failed = Some((off + done + w, off + done + n));
            }
            done += w;
            if w < n {
                break;
            }
        }
        // 共有で写しているページにも書いたものを (Linux はページのキャッシュに写してから WRITE: 写しにすぐ見える)
        let mut pos = off;
        while pos < off + done {
            let (pg, at) = (pos / PAGE, pos % PAGE);
            let n = (PAGE - at).min(off + done - pos);
            crate::vm::with_own_page(self.id(), pg, |p| p[at..at + n].copy_from_slice(&buf[pos - off..pos - off + n]));
            pos += n;
        }
        if cached {
            // 書いたものをページのキャッシュに
            let mut pos = off;
            let mut st = self.st.borrow_mut();
            while pos < off + done {
                let (pg, at) = ((pos / PAGE) as u64, pos % PAGE);
                let n = (PAGE - at).min(off + done - pos);
                let src = &buf[pos - off..pos - off + n];
                if let Some(p) = st.pages.get_mut(&pg) {
                    p[at..at + n].copy_from_slice(src);
                } else if n == PAGE {
                    st.pages.insert(pg, src.to_vec());
                    st.notup.remove(&pg);
                } else {
                    st.notup.insert(pg);
                }
                pos += n;
            }
        } else {
            let mut st = self.st.borrow_mut();
            let (first, last) = ((off / PAGE) as u64, ((off + done.max(1) - 1) / PAGE) as u64);
            st.pages.retain(|&p, _| p < first || p > last);
            st.notup.retain(|&p| p < first || p > last);
            st.ra_mark.retain(|&p| p < first || p > last);
        }
        if let Some((a, b)) = failed.filter(|_| cached) {
            self.not_uptodate(a, b);
        }
        // 大きさを足して、属性は聞きなおす (Linux の fuse_write_update_attr)
        let mut st = self.st.borrow_mut();
        if (off + done) as u64 > st.meta.size {
            st.meta.size = (off + done) as u64;
        }
        st.attr_until = 0;
        Ok(done)
    }

    /// [a, b) のかかるページを書きかけに (書けなかった WRITE: Linux の fuse_send_write_pages の ClearPageUptodate)
    fn not_uptodate(&self, a: usize, b: usize) {
        let mut st = self.st.borrow_mut();
        for pg in (a / PAGE) as u64..=((b.max(a + 1) - 1) / PAGE) as u64 {
            st.pages.remove(&pg);
            st.notup.insert(pg);
        }
    }

    /// 写しで書いたページを書き出す (Linux の fuse_writepages: WRITE_CACHE の WRITE を、待たずに答えを待つ force と、
    /// だれでもない (uid、gid、pid が 0) nocreds で。flags と lock_owner は 0)。キャッシュのページも同じ中身に。書いた
    /// あとは更新時刻が変わったかもしれないので、属性は聞きなおす (Linux の fuse_writepage_end)
    fn write_cache_page(&self, fh: u64, off: usize, buf: &[u8]) -> Result<(), i64> {
        let mut a = Vec::with_capacity(40);
        put64(&mut a, fh);
        put64(&mut a, off as u64);
        put32(&mut a, buf.len() as u32);
        put32(&mut a, WRITE_CACHE);
        put64(&mut a, 0);
        put32(&mut a, 0);
        put32(&mut a, 0);
        // 汚れた印を消すのも、キャッシュのページを同じ中身にするのも、送る前に (答えを待つあいだに write で書かれたら、そのページは
        // また汚れて、あとで新しい中身を送る。Linux の clear_page_dirty_for_io)
        let was = {
            let mut st = self.st.borrow_mut();
            let mut was = Vec::new();
            let mut done = 0;
            while done < buf.len() {
                let (pg, at) = (((off + done) / PAGE) as u64, (off + done) % PAGE);
                let n = (buf.len() - done).min(PAGE - at);
                if let Some(p) = st.pages.get_mut(&pg) {
                    p[at..at + n].copy_from_slice(&buf[done..done + n]);
                }
                if st.dirty.remove(&pg) {
                    was.push(pg);
                }
                done += n;
            }
            was
        };
        if let Err(e) = self.conn.request(WRITE, self.nodeid, &[&a, buf], 8, false, How::NoCreds) {
            self.st.borrow_mut().dirty.extend(was);
            return Err(e);
        }
        let mut st = self.st.borrow_mut();
        // 書き戻しのキャッシュは時刻と大きさがカーネルのものなので、聞きなおさない (Linux の fuse_writepage_end)
        if !self.conn.wb() {
            st.attr_until = 0;
        }
        Ok(())
    }

    /// READDIR を 1 回 (Linux の fuse_readdir_uncached: 入れ物の大きさは 4096 から max_pages まで)。linux_dirent64 を
    /// out に、入るだけ。答えは次に読む位置
    /// READDIR か READDIRPLUS を 1 つ送り、答えを linux_dirent64 にして out へ (Linux の fuse_readdir_uncached)。入れ物は
    /// max (読む人の大きさ) を 1 ページからマウントの max_pages までにしたもの。READDIRPLUS は入らなくなっても終わりまで
    /// 名前を覚え、覚えられなかったものはすぐに FORGET で返す。何か入れば、あとのしくじり (EIO) より入れた分を先に返す
    /// (Linux の getdents64)。何も入らなければ EINVAL
    fn readdir_fh(&self, fh: u64, flags: u32, pos: u64, max: usize, out: &mut Vec<u8>) -> Result<u64, i64> {
        let (_, _, max_pages) = self.conn.limits();
        let size = max.clamp(PAGE, max_pages * PAGE);
        let plus = self.use_readdirplus(pos);
        let mut a = Vec::with_capacity(40);
        put64(&mut a, fh);
        put64(&mut a, pos);
        put32(&mut a, size as u32);
        put32(&mut a, 0);
        put64(&mut a, 0);
        put32(&mut a, flags);
        put32(&mut a, 0);
        let o = self.conn.request(if plus { READDIRPLUS } else { READDIR }, self.nodeid, &[&a], size, true, How::Normal);
        // しくじっても atime は古い (Linux の fuse_invalidate_atime)
        self.st.borrow_mut().atime_stale = true;
        let o = o?;
        // READDIRPLUS の 1 つは entry_out (128) と fuse_dirent
        let ent = if plus { 128 } else { 0 };
        let start = out.len();
        let (mut p, mut next, mut over, mut small, mut err) = (0, pos, false, false, 0);
        while p + ent + 24 <= o.len() {
            let d = p + ent;
            let (ino, off, nl, ty) = (u64_at(&o, d), u64_at(&o, d + 8), u32_at(&o, d + 16) as usize, u32_at(&o, d + 20));
            if nl == 0 || nl > NAME_MAX {
                err = -EIO;
                break;
            }
            let rec = (ent + 24 + nl + 7) & !7;
            if p + rec > o.len() {
                break;
            }
            let name = &o[d + 24..d + 24 + nl];
            if name.contains(&b'/') {
                err = -EIO;
                break;
            }
            let reclen = (19 + nl + 1 + 7) & !7;
            if !over && out.len() + reclen > max {
                over = true;
                small = out.len() == start;
            }
            if !over {
                let at = out.len();
                out.extend_from_slice(&ino.to_le_bytes());
                out.extend_from_slice(&off.to_le_bytes());
                out.extend_from_slice(&(reclen as u16).to_le_bytes());
                out.push(ty as u8);
                out.extend_from_slice(name);
                out.resize(at + reclen, 0);
                next = off;
            } else if !plus {
                break;
            }
            if plus && self.link_plus(name, &o[p..d]).is_err() {
                self.force_forget(u64_at(&o, p));
            }
            p += rec;
        }
        if out.len() > start {
            Ok(next)
        } else if err != 0 {
            Err(err)
        } else if small {
            Err(crate::why::inval())
        } else {
            Ok(next)
        }
    }

    fn ioctl_fh(&self, fh: u64, dir: bool, cmd: u32, arg: usize) -> Result<i64, i64> {
        const IOC_WRITE: u32 = 1;
        const IOC_READ: u32 = 2;
        if !self.conn.allowed() {
            return Err(-EACCES);
        }
        let (d, size) = (cmd >> 30, ((cmd >> 16) & 0x3fff) as usize);
        let in_size = if d & IOC_WRITE != 0 { size } else { 0 };
        let out_size = if d & IOC_READ != 0 { size } else { 0 };
        let mut data = alloc::vec![0u8; in_size];
        if in_size > 0 {
            crate::proc::current().pt().copy_in(&mut data, arg).ok_or(-EFAULT)?;
        }
        let mut a = Vec::with_capacity(32);
        put64(&mut a, fh);
        put32(&mut a, if dir { IOCTL_DIR } else { 0 });
        put32(&mut a, cmd);
        put64(&mut a, arg as u64);
        put32(&mut a, in_size as u32);
        put32(&mut a, out_size as u32);
        // 答えの中身は 1 ページまで受け、頼んだ大きさをこえれば EIO (Linux の fuse_do_ioctl)
        let o = match self.conn.request(IOCTL, self.nodeid, &[&a, &data], 16 + out_size.max(PAGE), true, How::Normal) {
            Err(e) if e == -ENOSYS => return Err(-ENOTTY),
            r => r?,
        };
        if o.len() < 16 {
            return Err(-EIO);
        }
        let (mut result, flags) = (u32_at(&o, 0) as i32 as i64, u32_at(&o, 4));
        if result == -ENOSYS {
            result = -ENOTTY;
        }
        if flags & IOCTL_RETRY != 0 || o.len() - 16 > out_size {
            return Err(-EIO);
        }
        if o.len() > 16 {
            crate::proc::current().pt().copy_out(arg, &o[16..]).ok_or(-EFAULT)?;
        }
        if result < 0 { Err(result) } else { Ok(result) }
    }

    /// close のたび (Linux の fuse_flush): FOPEN_NOFLUSH でなければ、写しで書いたページを書き出してから FLUSH
    /// close の FLUSH (Linux の fuse_flush): 書いたものを書き出してから (書き戻しのキャッシュは時刻も: write_inode_now。
    /// そのときは FOPEN_NOFLUSH でも)。書き戻しのキャッシュは、そのあとの stat で聞きなおす (STATX_BLOCKS)
    fn flush_fh(&self, fh: u64, open_flags: u32) -> Result<(), i64> {
        let wb = self.wb();
        if open_flags & FOPEN_NOFLUSH != 0 && !wb {
            return Ok(());
        }
        if wb {
            self.write_back(How::Normal)?;
        } else {
            crate::vm::write_back_file(self.id())?;
        }
        if !self.conn.has(NO_FLUSH) {
            self.st.borrow_mut().blocks_stale |= wb;
            return Ok(());
        }
        let mut a = Vec::with_capacity(24);
        put64(&mut a, fh);
        put32(&mut a, 0);
        put32(&mut a, 0);
        put64(&mut a, 0);
        let r = match self.conn.request(FLUSH, self.nodeid, &[&a], 0, false, How::Force) {
            Err(e) if e == -ENOSYS => {
                self.conn.set_no(NO_FLUSH);
                Ok(())
            }
            r => r.map(|_| ()),
        };
        if r.is_ok() {
            self.st.borrow_mut().blocks_stale |= wb;
        }
        r
    }

    fn fsync_fh(&self, fh: u64, dir: bool, datasync: bool) -> Result<(), i64> {
        if dir || !self.conn.has(NO_FSYNC) {
            return Ok(());
        }
        let mut a = Vec::with_capacity(16);
        put64(&mut a, fh);
        put32(&mut a, if datasync { FSYNC_FDATASYNC } else { 0 });
        put32(&mut a, 0);
        match self.conn.request(FSYNC, self.nodeid, &[&a], 0, false, How::Normal) {
            Err(e) if e == -ENOSYS => {
                self.conn.set_no(NO_FSYNC);
                Ok(())
            }
            r => r.map(|_| ()),
        }
    }

    /// 開かずに読み書きするもの (exec など): OPEN して、すぐ RELEASE
    fn with_handle<R>(&self, flags: u32, f: impl FnOnce(&Handle) -> Result<R, i64>) -> Result<R, i64> {
        let h = Handle::open(self.rc(), flags)?;
        f(&h)
    }
}

impl Inode for Node {
    fn holds_data(&self) -> bool {
        true
    }
    fn cache_bits(&self, w: &mut crate::vfs::CacheBits) -> u64 {
        use crate::vfs::CacheBits;
        let st = self.st.borrow();
        st.pages.range(w.from..w.end()).for_each(|(&p, _)| w.set(CacheBits::HAVE, p));
        st.notup.range(w.from..w.end()).for_each(|&p| w.set(CacheBits::HAVE, p));
        st.dirty.range(w.from..w.end()).for_each(|&p| w.set(CacheBits::DIRTY, p));
        let next = st.pages.range(w.end()..).next().map_or(u64::MAX, |(&p, _)| p);
        st.notup.range(w.end()..).next().map_or(next, |&p| p.min(next))
    }
    fn id(&self) -> (usize, u64) {
        (self.conn.fs, self.nodeid)
    }
    fn meta(&self) -> Meta {
        self.st.borrow().meta
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn read_at(&self, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.with_handle(0, |h| h.read_at(off, buf))
    }
    fn write_at(&self, off: usize, buf: &[u8]) -> Result<usize, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.with_handle(1, |h| h.write_at(off, buf))
    }
    fn sleeps(&self) -> bool {
        true
    }
    fn getattr(&self) -> Result<(), i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.refresh(None)
    }
    /// FUSE は S_NOSEC を使わない (Linux の fuse_fill_super_common が SB_NOSEC を外す): 書く、切りつめる、chown の
    /// たびに security.capability を聞く (GETXATTR が ENOSYS になるまで)
    fn may_have_xattrs(&self) -> bool {
        self.conn.has(NO_GETXATTR)
    }
    /// 属性の blksize (2 のべきに切り下げ)。0 ならファイルシステムのブロックの大きさ (Linux の fuse_fillattr)
    fn blksize(&self) -> u32 {
        match self.st.borrow().blksize {
            0 => self.conn.st.borrow().blksize,
            b => 1 << b.ilog2(),
        }
    }
    /// FIBMAP (Linux の fuse_bmap: ふつうのファイルだけ)。fuseblk でなければ、BMAP が ENOSYS だったら 0。ほかのエラーも 0
    fn bmap(&self, block: u64) -> Option<Result<u64, i64>> {
        if self.st.borrow().meta.mode & S_IFMT != S_IFREG {
            return None;
        }
        let bs = {
            let st = self.conn.st.borrow();
            if st.bdev.is_none() || st.no_bmap {
                return Some(Ok(0));
            }
            st.blksize
        };
        let mut a = Vec::with_capacity(16);
        put64(&mut a, block);
        put32(&mut a, bs);
        put32(&mut a, 0);
        Some(Ok(match self.conn.request(BMAP, self.nodeid, &[&a], 8, false, How::Normal) {
            Ok(o) => u64_at(&o, 0),
            Err(e) => {
                if e == -ENOSYS {
                    self.conn.st.borrow_mut().no_bmap = true;
                }
                0
            }
        }))
    }
    fn open_file(&self, flags: u32) -> Option<Result<InodeRef, i64>> {
        crate::cell::may_sleep("may ask a FUSE server");
        Some(Handle::open(self.rc(), flags).map(|h| h as InodeRef))
    }
    fn no_atomic_mkdir(&self) -> bool {
        true
    }
    fn create_open(&self, name: &str, mode: u32, flags: u32) -> Option<Result<(InodeRef, InodeRef), i64>> {
        crate::cell::may_sleep("may ask a FUSE server");
        if !self.conn.has(NO_CREATE) {
            return None;
        }
        self.create_file(name, mode, flags).transpose()
    }
    fn owns_new(&self) -> bool {
        true
    }
    /// umount -f (MNT_FORCE。Linux の fuse_umount_begin): つながりを切る (待っている要求は ECONNABORTED、サーバーの read は
    /// ENODEV)。外せるかはそのあとで見る
    fn umount_begin(&self) {
        self.conn.abort();
    }
    /// umount: もう FORGET は送らない (Linux は SB_ACTIVE を落としてから inode を捨てる)。fuseblk は、INIT が答えられて
    /// いれば DESTROY を送って答えを待ち (だれでもない名前で、SIGKILL でも止まらない: Linux の fuse_send_destroy)、
    /// それから切って、もとのブロック装置を閉じる (loop の AUTOCLEAR はここで外れる)
    fn unmounted(&self) {
        let destroy = {
            let mut st = self.conn.st.borrow_mut();
            st.active = false;
            st.ctl = false;
            st.bdev.is_some() && st.connected && st.initialized && !st.conn_error
        };
        if destroy {
            let _ = self.conn.request(DESTROY, 0, &[], 0, false, How::NoCreds);
        }
        self.conn.abort();
        // 名前の覚えをみな捨てる。サーバーが、ディレクトリの中の名前にそのディレクトリ自身や上のものの nodeid を答えていると、覚えどうしが
        // 輪になって持ちあい、だれも使わなくなっても、inode とそのページのメモリがもどらない (切ったあとなので、もう増えない)
        let nodes: Vec<Rc<Node>> = self.conn.st.borrow().nodes.values().filter_map(|w| w.upgrade()).collect();
        let names: Vec<_> = nodes.iter().map(|n| core::mem::take(&mut n.st.borrow_mut().entries)).collect();
        drop(names);
        drop(nodes);
        let bdev = self.conn.st.borrow_mut().bdev.take();
        drop(bdev);
    }
    /// Linux の fuse_permission: default_permissions なら mode と持ち主で、ないなら mode はサーバーが決める (ふつうの
    /// ファイルを動かすのだけは、x がどれかになければだめ)。どちらも、覚えた属性が古ければ GETATTR で聞きなおして
    /// から見る。default_permissions で EACCES なら、聞きなおしていなければもう 1 度 (根ははじめ rootmode だけで
    /// 持ち主が 0 なので、マウントしたばかりの根を root でない人が通るとき: 前は ~/mcp/search のように根を stat
    /// する前の実行が EACCES だった)
    fn permission(&self, m: &Meta, cred: &crate::cred::Cred, want: u32) -> Option<Result<(), i64>> {
        if !self.conn.allowed() {
            return Some(Err(-EACCES));
        }
        let dp = self.conn.st.borrow().default_permissions;
        let exec = want & crate::cred::X != 0 && m.mode & S_IFMT == S_IFREG;
        let mut refreshed = false;
        if (dp || exec) && !fresh(self.st.borrow().attr_until) {
            refreshed = true;
            if let Err(e) = self.do_getattr(None) {
                return Some(Err(e));
            }
        }
        let now = if refreshed { self.meta() } else { *m };
        if dp {
            let posix = self.conn.st.borrow().posix_acl;
            let check = |m: &Meta| if posix { self.check_acl(cred, m, want) } else { cred.check(m, want) };
            let mut r = check(&now);
            if r == Err(-EACCES) && !refreshed {
                if let Err(e) = self.do_getattr(None) {
                    return Some(Err(e));
                }
                r = check(&self.meta());
            }
            return Some(r);
        }
        if exec && now.mode & 0o111 == 0 {
            if refreshed {
                return Some(Err(-EACCES));
            }
            if let Err(e) = self.do_getattr(None) {
                return Some(Err(e));
            }
            if self.meta().mode & 0o111 == 0 {
                return Some(Err(-EACCES));
            }
        }
        Some(Ok(()))
    }
    fn access(&self, mask: u32) -> Option<Result<(), i64>> {
        crate::cell::may_sleep("may ask a FUSE server");
        if !self.conn.allowed() {
            return Some(Err(-EACCES));
        }
        if self.conn.st.borrow().default_permissions {
            return None;
        }
        if !self.conn.has(NO_ACCESS) {
            return Some(Ok(()));
        }
        let mut a = Vec::with_capacity(8);
        put32(&mut a, mask & 7);
        put32(&mut a, 0);
        Some(match self.conn.request(ACCESS, self.nodeid, &[&a], 0, false, How::Normal) {
            Err(e) if e == -ENOSYS => {
                self.conn.set_no(NO_ACCESS);
                Ok(())
            }
            r => r.map(|_| ()),
        })
    }
    fn getxattr(&self, name: &str) -> Result<Vec<u8>, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        let (n, _) = self.getxattr_sized(name, 0).unwrap()?;
        let (_, v) = self.getxattr_sized(name, n.max(1)).unwrap()?;
        Ok(v)
    }
    fn getxattr_sized(&self, name: &str, size: usize) -> Option<Result<(usize, Vec<u8>), i64>> {
        crate::cell::may_sleep("may ask a FUSE server");
        Some((|| {
            if !self.conn.has(NO_GETXATTR) {
                return Err(-EOPNOTSUPP);
            }
            let mut a = Vec::with_capacity(8);
            put32(&mut a, size as u32);
            put32(&mut a, 0);
            let (out, var) = if size == 0 { (8, false) } else { (size, true) };
            match self.conn.request(GETXATTR, self.nodeid, &[&a, &cname(name)], out, var, How::Normal) {
                Ok(o) if size == 0 => Ok((u32_at(&o, 0) as usize, Vec::new())),
                Ok(o) => Ok((o.len(), o)),
                Err(e) if e == -ENOSYS => {
                    self.conn.set_no(NO_GETXATTR);
                    Err(-EOPNOTSUPP)
                }
                Err(e) => Err(e),
            }
        })())
    }
    fn listxattr(&self) -> Result<Vec<String>, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        let (n, _) = self.listxattr_sized(0).unwrap()?;
        if n == 0 {
            return Ok(Vec::new());
        }
        let (_, v) = self.listxattr_sized(n).unwrap()?;
        Ok(v.split(|&b| b == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect())
    }
    fn listxattr_sized(&self, size: usize) -> Option<Result<(usize, Vec<u8>), i64>> {
        crate::cell::may_sleep("may ask a FUSE server");
        Some((|| {
            if !self.conn.allowed() {
                return Err(-EACCES);
            }
            if !self.conn.has(NO_LISTXATTR) {
                return Err(-EOPNOTSUPP);
            }
            let mut a = Vec::with_capacity(8);
            put32(&mut a, size as u32);
            put32(&mut a, 0);
            let (out, var) = if size == 0 { (8, false) } else { (size, true) };
            match self.conn.request(LISTXATTR, self.nodeid, &[&a], out, var, How::Normal) {
                Ok(o) if size == 0 => Ok((u32_at(&o, 0) as usize, Vec::new())),
                Ok(o) => {
                    // 名前はみな 0 で終わること (Linux の fuse_verify_xattr_list)
                    if o.last().is_some_and(|&b| b != 0) || o.windows(2).any(|w| w == [0, 0]) || o.first() == Some(&0) {
                        return Err(-EIO);
                    }
                    Ok((o.len(), o))
                }
                Err(e) if e == -ENOSYS => {
                    self.conn.set_no(NO_LISTXATTR);
                    Err(-EOPNOTSUPP)
                }
                Err(e) => Err(e),
            }
        })())
    }
    fn setxattr(&self, name: &str, value: Option<&[u8]>, flags: u32) -> Result<(), i64> {
        self.set_xattr(name, value, flags, 0)
    }
    /// FUSE はいつも ACL を持つ (Linux の fuse_fill_super_common の SB_POSIXACL。POSIX_ACL がなければ、ACL は聞いて
    /// 書くだけで許しには使わない: fuse_get_inode_acl)
    fn posix_acl(&self) -> bool {
        true
    }
    fn get_acl(&self, kind: usize) -> Result<Option<vfs::acl::Acl>, i64> {
        self.acl(kind)
    }
    /// Linux の fuse_set_acl: SETXATTR (flags 0) か REMOVEXATTR。POSIX_ACL なら覚えた ACL と属性を忘れる
    fn set_acl(&self, kind: usize, acl: Option<&vfs::acl::Acl>) -> Result<(), i64> {
        if !self.conn.has(NO_SETXATTR) {
            return Err(-EOPNOTSUPP);
        }
        let name = vfs::acl::name(kind);
        let r = match acl {
            Some(a) => {
                let v = vfs::acl::to_xattr(a, &|_, id| id);
                if v.len() > PAGE {
                    return Err(-E2BIG);
                }
                // POSIX_ACL のサーバーには、書く人がファイルのグループでも CAP_FSETID もなければ setgid を落とさせる
                // (Linux の in_group_or_capable。POSIX_ACL でないサーバーは ACL を素通しにするだけなので落とさない)
                let c = crate::cred::current();
                let kill = self.conn.st.borrow().posix_acl && !(c.in_group(self.meta().gid) || c.capable(crate::cred::CAP_FSETID));
                self.set_xattr(name, Some(&v), 0, if kill { SETXATTR_ACL_KILL_SGID } else { 0 })
            }
            None => self.setxattr(name, None, 0),
        };
        if self.conn.st.borrow().posix_acl {
            self.forget_acls();
            self.stale();
        }
        r
    }
    fn truncate(&self, len: usize) -> Result<(), i64> {
        self.truncate_fh(len, None)
    }
    /// READLINK (覚えない: Linux の cache_symlinks なし。atime が古くなる)
    fn readlink(&self) -> Result<String, i64> {
        if self.meta().mode & S_IFMT != S_IFLNK {
            return Err(crate::why::inval());
        }
        let o = self.conn.request(READLINK, self.nodeid, &[], PAGE - 1, true, How::Normal);
        self.st.borrow_mut().atime_stale = true;
        String::from_utf8(o?).map_err(|_| -EIO)
    }
    /// 覚えている名前 (期限のあいだ) か LOOKUP (Linux の fuse_lookup と fuse_dentry_revalidate)
    fn lookup(&self, name: &str) -> Result<InodeRef, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.lookup_in(name, false)
    }
    /// 覚えていても LOOKUP で見なおす (Linux の fuse_dentry_revalidate の LOOKUP_EXCL と LOOKUP_RENAME_TARGET)
    fn lookup_fresh(&self, name: &str) -> Result<InodeRef, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.lookup_in(name, true)
    }
    fn readdir(&self) -> Result<Vec<DirEntry>, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        let h = Handle::open(self.rc(), crate::arch::abi::O_DIRECTORY)?;
        let mut list = Vec::new();
        let mut pos = 0;
        loop {
            let mut out = Vec::new();
            let next = self.readdir_fh(h.fh, h.flags, pos, 65536, &mut out)?;
            if out.is_empty() {
                break;
            }
            let mut p = 0;
            while p < out.len() {
                let ino = u64_at(&out, p);
                let reclen = u16::from_le_bytes([out[p + 16], out[p + 17]]) as usize;
                let ty = out[p + 18] as u32;
                let name = &out[p + 19..p + reclen];
                let name = String::from_utf8_lossy(&name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())]).into_owned();
                if name != "." && name != ".." {
                    list.push(DirEntry { name, ino, mode: ty << 12 });
                }
                p += reclen;
            }
            pos = next;
        }
        Ok(list)
    }
    fn create(&self, name: &str, mode: u32, node: NewNode) -> Result<InodeRef, i64> {
        let umask = crate::proc::current().files().umask;
        let ty = node.type_bits();
        match node {
            NewNode::Dir => {
                let mut a = Vec::with_capacity(8);
                put32(&mut a, mode & 0o7777);
                put32(&mut a, umask);
                self.mk(MKDIR, name, &[&a, &cname(name)], S_IFDIR)
            }
            NewNode::Symlink(t) => self.mk(SYMLINK, name, &[&cname(name), &cname(&t)], S_IFLNK),
            node => {
                let rdev = match node {
                    NewNode::Dev(ma, mi) | NewNode::Blk(ma, mi) => (ma & 0xfff) << 8 | (mi & 0xff) | (mi & !0xff) << 12,
                    _ => 0,
                };
                let mut a = Vec::with_capacity(16);
                put32(&mut a, ty | (mode & 0o7777));
                put32(&mut a, rdev);
                put32(&mut a, umask);
                put32(&mut a, 0);
                self.mk(MKNOD, name, &[&a, &cname(name)], ty)
            }
        }
    }
    fn link(&self, name: &str, target: &InodeRef) -> Result<(), i64> {
        let t = target.as_any().downcast_ref::<Node>().map(|n| n.rc()).or_else(|| target.as_any().downcast_ref::<Handle>().map(|h| h.node.clone())).ok_or(-vfs::EXDEV)?;
        let mut a = Vec::with_capacity(8);
        put64(&mut a, t.nodeid);
        let ty = t.meta().mode & S_IFMT;
        self.mk(LINK, name, &[&a, &cname(name)], ty)?;
        t.stale();
        Ok(())
    }
    fn unlink(&self, name: &str, rmdir: bool) -> Result<(), i64> {
        self.conn.request(if rmdir { RMDIR } else { UNLINK }, self.nodeid, &[&cname(name)], 0, false, How::Normal)?;
        let gone = {
            let mut st = self.st.borrow_mut();
            st.attr_until = 0;
            st.entries.remove(name)
        };
        if let Some((Some(n), _, _)) = gone {
            n.stale();
        }
        Ok(())
    }
    fn rename(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        self.rename2(old, newdir, new, 0)
    }
    fn rename_noreplace(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        self.rename2(old, newdir, new, RENAME_NOREPLACE)
    }
    fn exchange(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        self.rename2(old, newdir, new, RENAME_EXCHANGE)
    }
    /// 印はサーバーが作る (要求の uid と gid の持ちものに)
    fn rename_whiteout(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<Option<InodeRef>, i64> {
        self.rename2(old, newdir, new, RENAME_WHITEOUT).map(|_| None)
    }
    fn set_mode(&self, mode: u32) -> Result<(), i64> {
        self.setattr(FATTR_MODE, None, |a| a[68..72].copy_from_slice(&(mode & 0o7777).to_le_bytes()))
    }
    fn set_owner(&self, uid: Option<u32>, gid: Option<u32>) -> Result<(), i64> {
        let valid = if uid.is_some() { FATTR_UID } else { 0 } | if gid.is_some() { FATTR_GID } else { 0 };
        self.setattr(valid, None, |a| {
            a[76..80].copy_from_slice(&uid.unwrap_or(0).to_le_bytes());
            a[80..84].copy_from_slice(&gid.unwrap_or(0).to_le_bytes());
        })
    }
    fn set_mtime(&self, ns: u64) -> Result<(), i64> {
        self.set_times(None, Some(ns))
    }
    fn set_times(&self, atime: Option<u64>, mtime: Option<u64>) -> Result<(), i64> {
        let valid = if atime.is_some() { FATTR_ATIME } else { 0 } | if mtime.is_some() { FATTR_MTIME } else { 0 };
        self.setattr(valid, None, |a| {
            let (at, mt) = (atime.unwrap_or(0), mtime.unwrap_or(0));
            a[32..40].copy_from_slice(&(at / 1_000_000_000).to_le_bytes());
            a[40..48].copy_from_slice(&(mt / 1_000_000_000).to_le_bytes());
            a[56..60].copy_from_slice(&((at % 1_000_000_000) as u32).to_le_bytes());
            a[60..64].copy_from_slice(&((mt % 1_000_000_000) as u32).to_le_bytes());
        })
    }
    /// 種類 (FUSE_SUPER_MAGIC) だけ (要求を送らない: statx の mgtime なども見る)。statfs(2) は try_statfs
    fn statfs(&self) -> [u8; 120] {
        let mut b = [0u8; 120];
        b[0..8].copy_from_slice(&SUPER_MAGIC.to_le_bytes());
        b
    }
    /// STATFS (Linux の fuse_statfs: ほかの人には種類だけ)
    fn try_statfs(&self) -> Result<[u8; 120], i64> {
        let mut b = self.statfs();
        if !self.conn.allowed() {
            return Ok(b);
        }
        let o = self.conn.request(STATFS, self.nodeid, &[], 80, false, How::Normal)?;
        // struct kstatfs: blocks bfree bavail files ffree (u64)、bsize namelen frsize (u32)
        let (bsize, namelen, frsize) = (u32_at(&o, 40) as u64, u32_at(&o, 44) as u64, u32_at(&o, 48) as u64);
        let frsize = if frsize == 0 { bsize } else { frsize };
        for (off, v) in [(8, bsize), (16, u64_at(&o, 0)), (24, u64_at(&o, 8)), (32, u64_at(&o, 16)), (40, u64_at(&o, 24)), (48, u64_at(&o, 32)), (64, namelen), (72, frsize)] {
            b[off..off + 8].copy_from_slice(&v.to_le_bytes());
        }
        Ok(b)
    }
}

// ---- 開いた口 ----

/// 開いた口 (OPEN / OPENDIR の fh: Linux の fuse_file)。file::Kind::Inode に入り、最後の口が閉じたら RELEASE
pub struct Handle {
    node: Rc<Node>,
    fh: u64,
    /// 開いたときの印 (OPEN と READ と RELEASE の flags: Linux の f_flags)
    flags: u32,
    open_flags: u32,
    dir: bool,
    /// OPEN を送らなかった (サーバーが ENOSYS: no_open)。RELEASE もいらない
    no_release: bool,
    poll: Rc<PollWait>,
    /// 先読みのまど (Linux の file_ra_state: 開いた口ごと)
    ra: Cell<Ra>,
}

/// 先読みのまど (ページの番号で。Linux の file_ra_state): いまのまど [start, start + size) と、その終わりの async_size
/// ページ (そのはじめに印)
#[derive(Clone, Copy)]
struct Ra {
    start: u64,
    size: u64,
    async_size: u64,
    /// 前の読みの終わり (バイト。u64::MAX はまだ読んでいない: Linux の -1)
    prev_pos: u64,
    /// 写したところのフォルトでキャッシュになかった数 (あったら 1 へらす: Linux の mmap_miss)
    mmap_miss: u16,
    /// まどの大きさ (開いたときのつながりの ra_pages。fadvise の SEQUENTIAL で 2 倍: Linux の f_ra.ra_pages)
    ra_pages: u64,
    /// fadvise の RANDOM: 先読みせず頼んだ分だけ (Linux の FMODE_RANDOM)
    random: bool,
}

impl Ra {
    fn new(ra_pages: u64) -> Ra {
        Ra { start: 0, size: 0, async_size: 0, prev_pos: u64::MAX, mmap_miss: 0, ra_pages, random: false }
    }
}

/// はじめのまど (Linux の get_init_ra_size: 頼んだ分を 2 のべきに上げて、max の 1/32 までなら 4 倍、1/4 までなら 2 倍、
/// ほかは max)
fn init_ra_size(req: u64, max: u64) -> u64 {
    let n = req.next_power_of_two();
    if n <= max / 32 {
        n * 4
    } else if n <= max / 4 {
        n * 2
    } else {
        max
    }
}

/// 次のまど (Linux の get_next_ra_size: max の 1/16 より小さければ 4 倍、1/2 までなら 2 倍、ほかは max)
fn next_ra_size(cur: u64, max: u64) -> u64 {
    if cur < max / 16 {
        4 * cur
    } else if cur <= max / 2 {
        2 * cur
    } else {
        max
    }
}

/// poll で待つもの (Linux の fuse_file の kh と poll_wait)。起こしを頼んだら、つながりの polled からも (kh で引く)
struct PollWait {
    kh: u64,
    /// 待つ人の数 (Linux の waitqueue_active: vfs::PollWaiter)
    waiters: Cell<u32>,
    /// 起こされた回数 (NOTIFY_POLL と、つながりが切れたとき。聞いているあいだに起こされたかを見る)
    wakes: Cell<u64>,
}

impl PollWait {
    fn new(kh: u64) -> Rc<PollWait> {
        Rc::new(PollWait { kh, waiters: Cell::new(0), wakes: Cell::new(0) })
    }
}

impl Handle {
    /// 書く (Node::write_lock の中で)
    fn write_locked(&self, off: usize, buf: &[u8]) -> Result<usize, i64> {
        let direct = self.open_flags & FOPEN_DIRECT_IO != 0;
        if !direct && self.node.wb() {
            return self.node.write_cached(self.fh, self.flags, off, buf);
        }
        self.node.write_fh(self.fh, self.flags, off, buf, !direct)
    }

    fn open(node: Rc<Node>, flags: u32) -> Result<Rc<Handle>, i64> {
        let dir = node.meta().is_dir();
        let conn = node.conn.clone();
        let poll = PollWait::new(conn.next_kh());
        let flags = (flags & !(O_CREAT | O_EXCL | O_NOCTTY | O_TRUNC | O_CLOEXEC)) | O_LARGEFILE;
        let no = if dir { NO_OPENDIR } else { NO_OPEN };
        let (fh, open_flags, no_release) = if !conn.has(no) {
            (0, 0, true)
        } else {
            let mut a = Vec::with_capacity(8);
            put32(&mut a, flags);
            put32(&mut a, 0);
            match conn.request(if dir { OPENDIR } else { OPEN }, node.nodeid, &[&a], 16, false, How::Normal) {
                Ok(o) => (u64_at(&o, 0), u32_at(&o, 8), false),
                Err(e) if e == -ENOSYS => {
                    conn.set_no(no);
                    (0, 0, true)
                }
                Err(e) => return Err(e),
            }
        };
        // FOPEN_KEEP_CACHE がなければ、読んだページを捨てる (Linux の fuse_finish_open の invalidate_inode_pages2)
        if !dir && open_flags & FOPEN_KEEP_CACHE == 0 {
            node.invalidate();
        }
        if !dir {
            node.link_write(fh, flags);
        }
        Ok(Rc::new(Handle { ra: Cell::new(Ra::new(node.conn.ra_pages())), node, fh, flags, open_flags, dir, no_release, poll }))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let gone = self.node.conn.st.borrow_mut().polled.remove(&self.poll.kh);
        drop(gone);
        // 書き戻しのキャッシュの書ける口: 最後のものなら、のこっている汚れたページと時刻を先に
        if !self.dir && self.flags & 3 != 0 && self.node.wb() {
            let last = {
                let mut st = self.node.st.borrow_mut();
                if let Some(i) = st.wfh.iter().rposition(|&f| f == self.fh) {
                    st.wfh.remove(i);
                }
                st.wfh.is_empty() && (!st.dirty.is_empty() || st.times_dirty)
            };
            if last {
                self.node.queue_write_back(self.fh);
            }
        }
        if self.no_release {
            return;
        }
        let mut a = Vec::with_capacity(24);
        put64(&mut a, self.fh);
        put32(&mut a, self.flags);
        put32(&mut a, 0);
        put64(&mut a, 0);
        let op = if self.dir { RELEASEDIR } else { RELEASE };
        let conn = &self.node.conn;
        if let Ok(r) = conn.make(op, self.node.nodeid, &[&a], 0, false, How::NoCreds, Some(ignore_end)) {
            conn.queue(r);
        }
    }
}

impl Inode for Handle {
    fn holds_data(&self) -> bool {
        true
    }
    fn cache_bits(&self, w: &mut crate::vfs::CacheBits) -> u64 {
        self.node.cache_bits(w)
    }
    fn id(&self) -> (usize, u64) {
        self.node.id()
    }
    fn meta(&self) -> Meta {
        self.node.meta()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn read_at(&self, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        if self.dir {
            return Err(-vfs::EISDIR);
        }
        if self.open_flags & FOPEN_DIRECT_IO != 0 {
            return self.node.direct_read(self.fh, self.flags, off, buf);
        }
        // ファイルの終わりより先まで読むなら、覚えが古ければ大きさを聞きなおす (Linux の fuse_cache_read_iter)
        if off + buf.len() > self.meta().size as usize && !fresh(self.node.st.borrow().attr_until) {
            self.node.do_getattr(Some(self.fh))?;
        }
        self.node.cached_read(self.fh, self.flags, &self.ra, off, buf)
    }
    fn write_at(&self, off: usize, buf: &[u8]) -> Result<usize, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        let _w = self.node.write_lock()?;
        self.write_locked(off, buf)
    }
    fn write_append(&self, buf: &[u8]) -> Result<(usize, usize), i64> {
        let _w = self.node.write_lock()?;
        let off = self.meta().size as usize;
        self.write_locked(off, buf).map(|n| (n, off))
    }
    /// 写しで書いた (書き戻しのキャッシュ: 更新時刻をいまに。あとで SETATTR: Linux の page_mkwrite の file_update_time)
    fn page_written(&self, _foff: usize, touch: bool) -> Result<(), i64> {
        if touch && !self.dir && self.node.wb() {
            let mut st = self.node.st.borrow_mut();
            let now = crate::timer::stamp_ns();
            st.meta.mtime = now;
            st.meta.ctime = now;
            st.times_dirty = true;
            Node::mark_dirtied(&mut st);
        }
        Ok(())
    }
    fn sleeps(&self) -> bool {
        true
    }
    /// ふつうのファイルの poll はサーバーに聞く (Linux の fuse_file_poll。ディレクトリは DEFAULT_POLLMASK で、epoll には
    /// 入れられない)
    fn polls(&self) -> bool {
        !self.dir
    }
    /// POLL (fh、kh、flags、events)。待つ人がいれば SCHEDULE_NOTIFY で起こしを頼む (kh を polled に)。ENOSYS なら二度と
    /// 聞かずに DEFAULT_POLLMASK、ほかのしくじり (切れた ...) は POLLERR。ビットは Linux の mangle_poll / demangle_poll の
    /// とおり、知っているものだけ
    fn poll(&self, events: u32) -> u32 {
        const DEFAULT_POLLMASK: u32 = 0x145;
        const KNOWN: u32 = 0x27ff;
        const SCHEDULE_NOTIFY: u32 = 1;
        let conn = &self.node.conn;
        if !conn.has(NO_POLL) {
            return DEFAULT_POLLMASK;
        }
        let w = &self.poll;
        let mut flags = 0;
        if w.waiters.get() > 0 {
            flags |= SCHEDULE_NOTIFY;
            conn.st.borrow_mut().polled.entry(w.kh).or_insert_with(|| Rc::downgrade(w));
        }
        let mut a = Vec::with_capacity(24);
        put64(&mut a, self.fh);
        put64(&mut a, w.kh);
        put32(&mut a, flags);
        put32(&mut a, events & KNOWN);
        match conn.request(POLL, self.node.nodeid, &[&a], 8, false, How::Normal) {
            Ok(o) => u32_at(&o, 0) & KNOWN,
            Err(e) if e == -ENOSYS => {
                conn.set_no(NO_POLL);
                DEFAULT_POLLMASK
            }
            Err(_) => crate::file::POLLERR,
        }
    }
    fn poll_waiter(&self, on: bool) {
        let w = &self.poll.waiters;
        w.set(if on { w.get() + 1 } else { w.get() - 1 });
    }
    fn poll_wakes(&self) -> Option<(usize, u64)> {
        (!self.dir).then(|| (Rc::as_ptr(&self.poll) as usize, self.poll.wakes.get()))
    }
    /// fstat も GETATTR_FH なし (Linux の fuse_getattr は file をわたさない。読むときの大きさの聞きなおしは FH つき)
    fn getattr(&self) -> Result<(), i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.node.refresh(None)
    }
    /// direct_io の口の書きこみは security.capability を聞かない (Linux の fuse_direct_write_iter は file_remove_privs
    /// をよばない。ftruncate は聞くが、aios はここで見分けられないので聞かない)
    fn may_have_xattrs(&self) -> bool {
        self.open_flags & FOPEN_DIRECT_IO == 0 && self.node.may_have_xattrs()
    }
    fn blksize(&self) -> u32 {
        self.node.blksize()
    }
    fn bmap(&self, block: u64) -> Option<Result<u64, i64>> {
        if self.dir {
            return None;
        }
        self.node.bmap(block)
    }
    fn flush(&self) -> Result<(), i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        if self.dir {
            return Ok(());
        }
        self.node.flush_fh(self.fh, self.open_flags)
    }
    fn sync(&self) -> Result<(), i64> {
        self.node.fsync_fh(self.fh, self.dir, false)
    }
    /// fsync / fdatasync / msync (Linux の fuse_fsync): 写しで書いたページ (書き戻しのキャッシュは write で書いたページも)
    /// を書き出し、書き戻しのキャッシュは時刻を SETATTR で (sync_inode_metadata: fdatasync も)、それから FSYNC
    fn fsync_file(&self, datasync: bool) -> Option<Result<(), i64>> {
        if self.dir {
            return None;
        }
        let n = &self.node;
        let wb = n.wb();
        Some(
            crate::vm::write_back_file(self.id())
                .and_then(|_| if wb { n.write_dirty() } else { Ok(()) })
                .and_then(|_| if wb { n.flush_times(How::Normal) } else { Ok(()) })
                .and_then(|_| {
                    if wb {
                        let mut st = n.st.borrow_mut();
                        if st.dirty.is_empty() && !st.times_dirty {
                            st.dirtied = None;
                        }
                    }
                    n.fsync_fh(self.fh, false, datasync)
                }),
        )
    }
    /// Linux の fuse_file_mmap: FOPEN_DIRECT_IO の口は、MAP_SHARED なら ENODEV (FUSE_DIRECT_IO_ALLOW_MMAP はない)、
    /// MAP_PRIVATE ならキャッシュを捨ててからページのキャッシュで
    fn mmap_check(&self, shared: bool) -> Result<(), i64> {
        if self.open_flags & FOPEN_DIRECT_IO != 0 {
            if shared {
                return Err(-ENODEV);
            }
            self.node.st.borrow_mut().drop_pages();
        }
        Ok(())
    }
    fn fault_read(&self, off: usize, buf: &mut [u8], ra: &vfs::FaultRa) -> Result<usize, i64> {
        if self.dir {
            return Err(-vfs::EISDIR);
        }
        self.node.fault_read(self.fh, self.flags, &self.ra, ra, off, buf)
    }
    /// 先読みの知らせ (Linux の generic_fadvise: FUSE は fadvise を持たない)。NORMAL はまどをもとに、RANDOM は先読み
    /// しない、SEQUENTIAL はまどを 2 倍に、WILLNEED はそこを先読み (ra_pages か max_pages まで)、DONTNEED はまるごと
    /// 入るページ (終わりがページの途中でファイルの終わりでもなければ、そのページはのこす) を、写していなければ捨てる
    fn fadvise(&self, advice: u64, off: u64, len: u64) {
        let endbyte = match off.checked_add(len) {
            Some(e) if len != 0 => e - 1,
            _ => i64::MAX as u64,
        };
        let mut r = self.ra.get();
        match advice {
            0 => {
                r.ra_pages = self.node.conn.ra_pages();
                r.random = false;
            }
            1 => r.random = true,
            2 => {
                r.ra_pages = self.node.conn.ra_pages() * 2;
                r.random = false;
            }
            3 => {
                let first = off / PAGE as u64;
                let n = (endbyte / PAGE as u64).wrapping_sub(first).wrapping_add(1);
                self.node.force_ra(self.fh, self.flags, &r, first, if n == 0 { u64::MAX } else { n });
            }
            4 => {
                let first = off.div_ceil(PAGE as u64);
                let mut last = endbyte / PAGE as u64;
                if endbyte % PAGE as u64 != PAGE as u64 - 1 && endbyte != self.meta().size.wrapping_sub(1) {
                    if last == 0 {
                        return self.ra.set(r);
                    }
                    last -= 1;
                }
                if last >= first {
                    let id = self.id();
                    let mut st = self.node.st.borrow_mut();
                    let held: Vec<u64> = st.pages.range(first..=last).map(|(&p, _)| p).filter(|&p| crate::vm::page_held(id, p as usize)).collect();
                    st.pages.retain(|&p, _| p < first || p > last || held.contains(&p));
                    st.notup.retain(|&p| p < first || p > last);
                    st.ra_mark.retain(|&p| p < first || p > last || held.contains(&p));
                }
            }
            _ => {}
        }
        self.ra.set(r);
    }
    fn write_page(&self, off: usize, buf: &[u8]) -> Result<(), i64> {
        self.node.write_cache_page(self.fh, off, buf)
    }
    /// 続いたページは max_pages と max_write まで 1 つの WRITE に (Linux の fuse_writepages)
    fn write_pages_max(&self) -> usize {
        let (_, max_write, max_pages) = self.node.conn.limits();
        max_pages.min(max_write / PAGE).max(1)
    }
    fn getdents(&self, pos: u64, max: usize, out: &mut Vec<u8>) -> Option<Result<u64, i64>> {
        crate::cell::may_sleep("may ask a FUSE server");
        Some(self.node.readdir_fh(self.fh, self.flags, pos, max, out))
    }
    fn ioctl(&self, cmd: u64, arg: usize) -> Option<Result<i64, i64>> {
        Some(self.node.ioctl_fh(self.fh, self.dir, cmd as u32, arg))
    }
    fn truncate(&self, len: usize) -> Result<(), i64> {
        self.node.truncate_fh(len, Some(self.fh))
    }
    fn permission(&self, m: &Meta, cred: &crate::cred::Cred, want: u32) -> Option<Result<(), i64>> {
        self.node.permission(m, cred, want)
    }
    fn access(&self, mask: u32) -> Option<Result<(), i64>> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.node.access(mask)
    }
    fn getxattr(&self, name: &str) -> Result<Vec<u8>, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.node.getxattr(name)
    }
    fn posix_acl(&self) -> bool {
        true
    }
    fn get_acl(&self, kind: usize) -> Result<Option<vfs::acl::Acl>, i64> {
        self.node.acl(kind)
    }
    fn set_acl(&self, kind: usize, acl: Option<&vfs::acl::Acl>) -> Result<(), i64> {
        self.node.set_acl(kind, acl)
    }
    fn getxattr_sized(&self, name: &str, size: usize) -> Option<Result<(usize, Vec<u8>), i64>> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.node.getxattr_sized(name, size)
    }
    fn listxattr(&self) -> Result<Vec<String>, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.node.listxattr()
    }
    fn listxattr_sized(&self, size: usize) -> Option<Result<(usize, Vec<u8>), i64>> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.node.listxattr_sized(size)
    }
    fn setxattr(&self, name: &str, value: Option<&[u8]>, flags: u32) -> Result<(), i64> {
        self.node.setxattr(name, value, flags)
    }
    fn readlink(&self) -> Result<String, i64> {
        self.node.readlink()
    }
    fn lookup(&self, name: &str) -> Result<InodeRef, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.node.lookup(name)
    }
    fn lookup_fresh(&self, name: &str) -> Result<InodeRef, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.node.lookup_fresh(name)
    }
    fn readdir(&self) -> Result<Vec<DirEntry>, i64> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.node.readdir()
    }
    fn create(&self, name: &str, mode: u32, node: NewNode) -> Result<InodeRef, i64> {
        self.node.create(name, mode, node)
    }
    fn no_atomic_mkdir(&self) -> bool {
        true
    }
    fn create_open(&self, name: &str, mode: u32, flags: u32) -> Option<Result<(InodeRef, InodeRef), i64>> {
        crate::cell::may_sleep("may ask a FUSE server");
        self.node.create_open(name, mode, flags)
    }
    fn owns_new(&self) -> bool {
        true
    }
    fn link(&self, name: &str, target: &InodeRef) -> Result<(), i64> {
        self.node.link(name, target)
    }
    fn unlink(&self, name: &str, rmdir: bool) -> Result<(), i64> {
        self.node.unlink(name, rmdir)
    }
    fn rename(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        self.node.rename(old, newdir, new)
    }
    fn rename_noreplace(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        self.node.rename_noreplace(old, newdir, new)
    }
    fn exchange(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        self.node.exchange(old, newdir, new)
    }
    fn rename_whiteout(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<Option<InodeRef>, i64> {
        self.node.rename_whiteout(old, newdir, new)
    }
    fn set_mode(&self, mode: u32) -> Result<(), i64> {
        self.node.set_mode(mode)
    }
    fn set_owner(&self, uid: Option<u32>, gid: Option<u32>) -> Result<(), i64> {
        self.node.set_owner(uid, gid)
    }
    fn set_mtime(&self, ns: u64) -> Result<(), i64> {
        self.node.set_mtime(ns)
    }
    fn set_times(&self, atime: Option<u64>, mtime: Option<u64>) -> Result<(), i64> {
        self.node.set_times(atime, mtime)
    }
    fn statfs(&self) -> [u8; 120] {
        self.node.statfs()
    }
    fn try_statfs(&self) -> Result<[u8; 120], i64> {
        self.node.try_statfs()
    }
}

// ---- fusectl (/sys/fs/fuse/connections: Linux の fs/fuse/control.c) ----
//
//   N/                     マウントしたつながり (N は FUSE のマウントのデバイスの番号 (st_dev)。0500、持ち主は user_id と
//                          group_id。マウントで足し、umount で消す。新しいものが先)
//   N/waiting              終わっていない要求の数 (0400。FORGET のほかはみな: INIT と RELEASE も)
//   N/abort                書くとつながりを切る (0200。umount -f と同じ)
//   N/max_background       INIT で決まる上限 (0600。書けるのは 0 から 65535 まで。aios は使わない)
//   N/congestion_threshold (同じ)
// ファイルシステムは 1 つだけ (どこにマウントしても同じもの: Linux の get_tree_single)。aios のちがい: ファイルの位置は
// 動かせて write でも進む (Linux は nonseekable_open で ESPIPE、write では進まない)、chmod と chown はできない。上限は
// 覚えるだけ (aios はうしろの要求をためない)

const FUSECTL_MAGIC: u64 = 0x6573_5543;
const ERANGE: i64 = 34;
/// (名前, mode)。読む順は新しいものから (Linux の dcache_readdir)
const CTL_FILES: [(&str, u32); 4] = [("waiting", 0o400), ("abort", 0o200), ("max_background", 0o600), ("congestion_threshold", 0o600)];

/// いまの fusectl の根 (だれも持たなくなったら、次のマウントで作りなおす)
static CTL_ROOT: crate::cell::Bkl<Option<Weak<CtlInode>>> = crate::cell::Bkl::new(None);

#[derive(Clone)]
enum Ctl {
    Root,
    Dir(Weak<Conn>),
    File(Weak<Conn>, u8),
}

pub struct CtlInode {
    fs: usize,
    node: Ctl,
    ino: u64,
    uid: u32,
    gid: u32,
    born: u64,
}

/// mount -t fusectl
pub fn mount_ctl(_data: &str) -> Result<InodeRef, i64> {
    let r = CTL_ROOT.get();
    if let Some(root) = r.as_ref().and_then(|w| w.upgrade()) {
        return Ok(root);
    }
    let root = Rc::new(CtlInode { fs: vfs::new_fs_id(), node: Ctl::Root, ino: 1, uid: 0, gid: 0, born: crate::timer::epoch_ns() });
    *r = Some(Rc::downgrade(&root));
    Ok(root)
}

/// fusectl にあるつながり (新しいものから)
fn ctl_conns() -> Vec<Rc<Conn>> {
    CONNS.get().iter().rev().filter_map(|w| w.upgrade()).filter(|c| c.st.borrow().ctl).collect()
}

/// つながりのディレクトリの名前 (Linux の fc->dev: カーネルの dev_t)
fn ctl_name(c: &Conn) -> String {
    let (ma, mi) = vfs::fs_dev(c.fs);
    alloc::format!("{}", (ma << 20) | mi)
}

/// root でないサーバーと書く人の上限 (Linux の max_user_bgreq と max_user_congthresh: RAM の 1/8192 を 392 で割ったもの)
fn user_limit() -> u32 {
    ((crate::memlayout::ram_size() >> 13) / 392).min(0xffff) as u32
}

/// Linux の kstrtoul (base 0): 頭の +、0x (16 進) と 0 (8 進)、終わりに改行 1 つまで。数がなければ EINVAL、あふれたら ERANGE
fn kstrtoul(b: &[u8]) -> Result<u64, i64> {
    let b = &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())];
    let mut s = b.strip_prefix(b"+").unwrap_or(b);
    let base = match s {
        [b'0', x, h, ..] if x | 0x20 == b'x' && h.is_ascii_hexdigit() => 16,
        [b'0', ..] => 8,
        _ => 10,
    };
    if base == 16 {
        s = &s[2..];
    }
    let (mut v, mut n, mut over) = (0u64, 0, false);
    while let Some(d) = s.get(n).and_then(|&c| (c as char).to_digit(base)) {
        match v.checked_mul(base as u64).and_then(|x| x.checked_add(d as u64)) {
            Some(x) => v = x,
            None => over = true,
        }
        n += 1;
    }
    if over {
        return Err(-ERANGE);
    }
    let rest = &s[n..];
    if n == 0 || !rest.strip_prefix(b"\n").unwrap_or(rest).is_empty() {
        return Err(crate::why::inval());
    }
    Ok(v)
}

impl CtlInode {
    /// まだ fusectl にあるつながり
    fn conn(&self) -> Option<Rc<Conn>> {
        match &self.node {
            Ctl::Dir(w) | Ctl::File(w, _) => w.upgrade().filter(|c| c.st.borrow().ctl),
            Ctl::Root => None,
        }
    }

    fn dir_of(&self, c: &Rc<Conn>) -> CtlInode {
        let st = c.st.borrow();
        CtlInode { fs: self.fs, node: Ctl::Dir(Rc::downgrade(c)), ino: 2 + c.fs as u64 * 5, uid: st.user_id, gid: st.group_id, born: st.born }
    }

    fn file_of(&self, i: usize) -> CtlInode {
        let Ctl::Dir(w) = &self.node else { unreachable!() };
        CtlInode { fs: self.fs, node: Ctl::File(w.clone(), i as u8), ino: self.ino + 1 + i as u64, uid: self.uid, gid: self.gid, born: self.born }
    }
}

impl Inode for CtlInode {
    fn id(&self) -> (usize, u64) {
        (self.fs, self.ino)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn meta(&self) -> Meta {
        let (mode, nlink) = match &self.node {
            Ctl::Root => (S_IFDIR | 0o755, 2 + ctl_conns().len() as u32),
            Ctl::Dir(_) => (S_IFDIR | 0o500, 2),
            Ctl::File(_, i) => (S_IFREG | CTL_FILES[*i as usize].1, 1),
        };
        let t = self.born;
        Meta { ino: self.ino, mode, nlink, uid: self.uid, gid: self.gid, size: 0, rdev: 0, blocks: 0, mtime: t, ctime: t, atime: t, btime: None }
    }
    /// 読む (abort は読めない: EINVAL)。消えたつながりは 0 バイト
    fn read_at(&self, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        let Ctl::File(_, i) = self.node else { return Err(-vfs::EISDIR) };
        if i == 1 {
            return Err(crate::why::inval());
        }
        let Some(c) = self.conn() else { return Ok(0) };
        let v = match i {
            0 => c.waiting.get(),
            2 => c.st.borrow().max_background as u64,
            _ => c.st.borrow().congestion as u64,
        };
        let s = alloc::format!("{}\n", v);
        let b = s.as_bytes();
        let off = off.min(b.len());
        let n = buf.len().min(b.len() - off);
        buf[..n].copy_from_slice(&b[off..off + n]);
        Ok(n)
    }
    /// abort は書けば切る (中身は見ない)。上限は頭から 1 回で、0 から 65535 まで (CAP_SYS_ADMIN がなければ user_limit
    /// まで)。waiting は書けない
    fn write_at(&self, off: usize, b: &[u8]) -> Result<usize, i64> {
        let Ctl::File(_, i) = self.node else { return Err(-vfs::EISDIR) };
        match i {
            0 => Err(crate::why::inval()),
            1 => {
                if let Some(c) = self.conn() {
                    c.abort();
                }
                Ok(b.len())
            }
            _ => {
                if off != 0 {
                    return Err(crate::why::inval());
                }
                let t = kstrtoul(&b[..b.len().min(66)])?;
                let admin = crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN);
                if t > if admin { 0xffff } else { user_limit() as u64 } {
                    return Err(crate::why::inval());
                }
                if let Some(c) = self.conn() {
                    let mut st = c.st.borrow_mut();
                    if i == 2 {
                        st.max_background = t as u32;
                    } else {
                        st.congestion = t as u32;
                    }
                }
                Ok(b.len())
            }
        }
    }
    fn whole_write(&self) -> bool {
        matches!(self.node, Ctl::File(..))
    }
    /// 0 バイトも数として読む (空なので EINVAL)
    fn writes_empty(&self) -> bool {
        matches!(self.node, Ctl::File(..))
    }
    fn truncate(&self, _: usize) -> Result<(), i64> {
        Ok(())
    }
    fn readlink(&self) -> Result<String, i64> {
        Err(crate::why::inval())
    }
    fn lookup(&self, name: &str) -> Result<InodeRef, i64> {
        match &self.node {
            Ctl::Root => ctl_conns().iter().find(|c| ctl_name(c) == name).map(|c| Rc::new(self.dir_of(c)) as InodeRef).ok_or(-ENOENT),
            Ctl::Dir(_) if self.conn().is_some() => {
                let i = CTL_FILES.iter().position(|f| f.0 == name).ok_or(-ENOENT)?;
                Ok(Rc::new(self.file_of(i)))
            }
            Ctl::Dir(_) => Err(-ENOENT),
            Ctl::File(..) => Err(-vfs::ENOTDIR),
        }
    }
    fn readdir(&self) -> Result<Vec<DirEntry>, i64> {
        let mut v = Vec::new();
        match &self.node {
            Ctl::Root => {
                for c in ctl_conns() {
                    v.push(DirEntry { name: ctl_name(&c), ino: self.dir_of(&c).ino, mode: S_IFDIR | 0o500 });
                }
            }
            Ctl::Dir(_) if self.conn().is_some() => {
                for i in (0..CTL_FILES.len()).rev() {
                    v.push(DirEntry { name: CTL_FILES[i].0.into(), ino: self.ino + 1 + i as u64, mode: S_IFREG | CTL_FILES[i].1 });
                }
            }
            Ctl::Dir(_) => {}
            Ctl::File(..) => return Err(-vfs::ENOTDIR),
        }
        Ok(v)
    }
    /// 作るのは EACCES (ふつうのファイル: Linux の lookup_open) か EPERM (mkdir など: i_op がない)
    fn create(&self, _: &str, _: u32, kind: NewNode) -> Result<InodeRef, i64> {
        Err(if matches!(kind, NewNode::File) { -EACCES } else { -EPERM })
    }
    fn link(&self, _: &str, _: &InodeRef) -> Result<(), i64> {
        Err(-EPERM)
    }
    fn unlink(&self, _: &str, _: bool) -> Result<(), i64> {
        Err(-EPERM)
    }
    fn rename(&self, _: &str, _: &InodeRef, _: &str) -> Result<(), i64> {
        Err(-EPERM)
    }
    fn set_mode(&self, _: u32) -> Result<(), i64> {
        Err(-EPERM)
    }
    fn set_owner(&self, _: Option<u32>, _: Option<u32>) -> Result<(), i64> {
        Err(-EPERM)
    }
    fn set_mtime(&self, _: u64) -> Result<(), i64> {
        Err(-EPERM)
    }
    fn statfs(&self) -> [u8; 120] {
        crate::tmpfs::statfs_bytes(FUSECTL_MAGIC, 4096, 0, 0, 0, 0)
    }
}

// ---- ときどきの書き出し (Linux の writeback の kupdate) ----
//
// MAP_SHARED で書いたページ (vm の読んだ写し) は書くのに眠る (WRITE の答えを待つ) ので、vfs の書き出しのスレッド
// (flusher: ext4 を 5 秒ごとに) ではなく、FUSE のためのスレッドで書く (答えないサーバーを待っても ext4 の書き出しは
// 止まらない)。はじめての FUSE のマウントで作る。vm.dirty_writeback_centisecs ごとに起き、vm.dirty_expire_centisecs
// より前に書きはじめたページのあるファイルを書く (vm::write_back_sleepy)。dirty_writeback_centisecs を 0 でない
// ちがう値にしたら、すぐに古くないものもみな (Linux の dirty_writeback_centisecs_handler の wakeup_flusher_threads)

struct Writeback {
    pid: u32,
    /// 古くなくても、書いたものをみな
    all: bool,
}

static WRITEBACK: crate::cell::Bkl<Writeback> = crate::cell::Bkl::new(Writeback { pid: 0, all: false });

/// 書き戻しのキャッシュの汚れたファイルを書き出す (sync(2)、syncfs、ときどきの書き出し: Linux の writeback の
/// writepages と write_inode)。fs があればそのファイルシステムだけ、older があればその tick までに汚れたものだけ。how は
/// SETATTR の送り手 (sync(2) と syncfs は Flusher)
fn write_back_all(fs: Option<usize>, older: Option<u64>, how: How) -> Result<(), i64> {
    let conns: Vec<Rc<Conn>> = CONNS.get().iter().filter_map(|w| w.upgrade()).filter(|c| c.wb()).collect();
    let mut err = None;
    for c in conns {
        if fs.is_some_and(|f| c.fs != f) {
            continue;
        }
        let nodes: Vec<Rc<Node>> = c.st.borrow().nodes.values().filter_map(|w| w.upgrade()).collect();
        for n in nodes {
            let due = n.st.borrow().dirtied.is_some_and(|t| older.is_none_or(|o| t <= o));
            if due && let Err(e) = n.write_back(how) {
                err.get_or_insert(e);
            }
        }
    }
    err.map_or(Ok(()), Err)
}

/// sync(2) と syncfs から (vm::sync_sleepy: main.rs が置く): 書き戻しのキャッシュを、書き出しのスレッドとして。それから
/// fuseblk と HAS_SYNCFS のつながりに SYNCFS を、呼んだ人の名前で (読むだけのものと umount したものはしない。ENOSYS なら
/// これからは送らない: Linux の fuse_sync_fs)。しくじれば、はじめのエラー
pub fn sync_fs(fs: Option<usize>) -> Result<(), i64> {
    let mut r = write_back_all(fs, None, How::Flusher);
    let conns: Vec<Rc<Conn>> = CONNS.get().iter().filter_map(|w| w.upgrade()).filter(|c| fs.is_none_or(|f| c.fs == f)).collect();
    for c in conns {
        let send = {
            let st = c.st.borrow();
            st.sync_fs && st.active && !vfs::sb_ro(c.fs)
        };
        if !send {
            continue;
        }
        match c.request(SYNCFS, ROOT_ID, &[&[0u8; 8]], 0, false, How::Normal) {
            Err(e) if e == -ENOSYS => c.st.borrow_mut().sync_fs = false,
            Err(e) => r = r.and(Err(e)),
            Ok(_) => {}
        }
    }
    r
}

fn writeback_chan() -> usize {
    &WRITEBACK as *const _ as usize
}

fn start_writeback() {
    let w = WRITEBACK.get();
    if w.pid == 0 {
        match crate::proc::kthread(b"fuse-writeback", writeback) {
            Some(pid) => w.pid = pid,
            None => println!("fuse: no writeback thread (pages written through MAP_SHARED go out at msync, fsync, close, sync)"),
        }
    }
}

/// 書き出しのスレッドを起こす (all なら古くないものもみな)。sysctl の vm.dirty_writeback_centisecs から
pub fn wake_writeback(all: bool) {
    let w = WRITEBACK.get();
    if w.pid != 0 {
        w.all |= all;
        crate::proc::wakeup(writeback_chan());
    }
}

extern "C" fn writeback() -> ! {
    use crate::timer::{HZ, ticks};
    use core::sync::atomic::Ordering::Relaxed;
    loop {
        let all = core::mem::take(&mut WRITEBACK.get().all);
        let every = crate::vm::DIRTY_WRITEBACK.load(Relaxed) as u64;
        // 1 回ぶんの、大きなロックを持っていた時間を /proc/bkl の (kernel thread) に (vfs の flusher と同じ)
        let t0 = crate::smp::timed_now();
        crate::smp::seg_begin(&crate::smp::Cause::Kthread, t0);
        let sw = crate::smp::SWITCHES.load(Relaxed);
        if all {
            let _ = crate::vm::write_back_sleepy(None, None);
            let _ = write_back_all(None, None, How::Normal);
        } else if every != 0 {
            let expire = crate::vm::DIRTY_EXPIRE.load(Relaxed) as u64 * HZ / 100;
            let _ = crate::vm::write_back_sleepy(None, Some(ticks().saturating_sub(expire)));
            let _ = write_back_all(None, Some(ticks().saturating_sub(expire)), How::Normal);
        }
        let slept = crate::smp::SWITCHES.load(Relaxed) != sw;
        let t1 = crate::smp::timed_now();
        crate::smp::account(crate::smp::Cause::Kthread, t1.saturating_sub(t0), slept, t1);
        if !WRITEBACK.get().all {
            let wait = if every == 0 { 60 * HZ } else { (every * HZ / 100).max(1) };
            let _ = crate::proc::sleep_until(writeback_chan(), ticks() + wait);
        }
    }
}
