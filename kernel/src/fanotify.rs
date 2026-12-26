// fanotify: ファイルのできごとを、そのファイルを開いた fd つきで知らせる (Linux の fs/notify/fanotify: fanotify_init と
// fanotify_mark)
//
// グループ (fanotify_init の fd) に印 (fanotify_mark) を置く: inode (ファイルかディレクトリ。FAN_EVENT_ON_CHILD なら中の
// もの)、マウント、ファイルシステム。できごと (開く、読む、書く、閉じる) は vfs::notify の file_event から来て、印の
// まとめ (inode、親、マウント、ファイルシステム) と無視する印 (ignore mask) で、グループごとに 1 つのできごとにする。
// 同じプロセスの同じファイルのできごとは、まだ読まれていないものに足す (Linux の fanotify_merge)。read はできごとごとに
// 24 バイト (struct fanotify_event_metadata) と、そのファイルを開いた fd (読む人の表に。その fd の読み書きと閉じるは
// 知らせない: OpenFile::nonotify)。ためるのは max_queued_events まで (こえたら 1 つだけ FAN_Q_OVERFLOW)
//
// 許しを待つできごと (FAN_OPEN_PERM、FAN_ACCESS_PERM、FAN_OPEN_EXEC_PERM: FAN_CLASS_CONTENT と PRE_CONTENT のグループ) は、
// 開く・読む・exec で開くプロセスを、読む人が write で答える (struct fanotify_response) まで眠らせる (vfs::notify::perm)。
//
// FID で知らせるグループ (FAN_REPORT_FID、DIR_FID、NAME、TARGET_FID: root でなくても作れる) は fd のかわりに、ファイル
// システムの f_fsid とファイルハンドル (と、入っているディレクトリのハンドルと名前) を知らせる。fd を渡せないできごと
// (作る、消す、名前を変える、属性、DELETE_SELF、MOVE_SELF) もこれで: vfs::notify の entry_event、rename_event、
// dentry_event、self_event、gone から。
//
// マウントの知らせ (FAN_REPORT_MNT: Linux 6.14 から) のグループは、マウントの namespace に印 (FAN_MARK_MNTNS、
// /proc/PID/ns/mnt の fd) を置いて、その中でマウントがついた・外れた (FAN_MNT_ATTACH、FAN_MNT_DETACH、動かしたものは両方)
// を、fd なしでマウントの番号 (statx の STATX_MNT_ID_UNIQUE のもの) の情報つきで受けとる (vfs::notify::mnt から。
// まとめない)。
//
// 中身の前の許し (FAN_PRE_ACCESS: Linux 6.14 から。FAN_CLASS_PRE_CONTENT のグループ、HSM を許すファイルシステム (ext4)
// だけ) は、読む・書く・切りつめる・写す (mmap) の前に、ファイルのどこか (ページにそろえた offset と count) を
// struct fanotify_event_info_range で知らせて答えを待つ (vfs::notify::pre から)。知らせるのは、開いたときにその
// ファイルを見る印があった口 (OpenFile::hsm: Linux の FMODE_FSNOTIFY_HSM) のものと、パスで切りつめるもの
use crate::cell::{Bkl, RefCell};
use crate::file::{self, Kind};
use crate::home::Spot;
use crate::proc;
use crate::vfs::{self, InodeRef};
use alloc::collections::VecDeque;
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed, Ordering::SeqCst};

const EAGAIN: i64 = 11;
const EBADF: i64 = 9;
const EPERM: i64 = 1;
const ENOENT: i64 = 2;
const EEXIST: i64 = 17;
const ENOTDIR: i64 = 20;
const EISDIR: i64 = 21;
const EMFILE: i64 = 24;
const ENOSPC: i64 = 28;
const EOPNOTSUPP: i64 = 95;
const ENODEV: i64 = 19;

// fanotify_init の flags
const FAN_CLOEXEC: u32 = 0x1;
const FAN_NONBLOCK: u32 = 0x2;
const FAN_CLASS_CONTENT: u32 = 0x4;
const FAN_CLASS_PRE_CONTENT: u32 = 0x8;
const CLASS_BITS: u32 = 0xc;
const FAN_UNLIMITED_QUEUE: u32 = 0x10;
const FAN_UNLIMITED_MARKS: u32 = 0x20;
const FAN_ENABLE_AUDIT: u32 = 0x40;
const FAN_REPORT_PIDFD: u32 = 0x80;
const FAN_REPORT_TID: u32 = 0x100;
const FAN_REPORT_FID: u32 = 0x200;
const FAN_REPORT_DIR_FID: u32 = 0x400;
const FAN_REPORT_NAME: u32 = 0x800;
const FAN_REPORT_TARGET_FID: u32 = 0x1000;
const FAN_REPORT_FD_ERROR: u32 = 0x2000;
const FAN_REPORT_MNT: u32 = 0x4000;
const FID_BITS: u32 = FAN_REPORT_FID | FAN_REPORT_DIR_FID | FAN_REPORT_NAME | FAN_REPORT_TARGET_FID;
const ADMIN_INIT_FLAGS: u32 =
    FAN_CLASS_CONTENT | FAN_CLASS_PRE_CONTENT | FAN_REPORT_TID | FAN_REPORT_PIDFD | FAN_REPORT_FD_ERROR | FAN_UNLIMITED_QUEUE | FAN_UNLIMITED_MARKS;
const USER_INIT_FLAGS: u32 = FID_BITS | FAN_REPORT_MNT | FAN_CLOEXEC | FAN_NONBLOCK;
const INIT_FLAGS: u32 = ADMIN_INIT_FLAGS | USER_INIT_FLAGS;

// event_f_flags (知らせの fd を開く口) に使えるもの
const O_ACCMODE: u32 = 3;
const O_APPEND: u32 = 0o2000;
const O_NONBLOCK: u32 = 0o4000;
const O_DSYNC: u32 = 0o10000;
const O_LARGEFILE: u32 = crate::arch::abi::O_LARGEFILE;
const O_NOATIME: u32 = 0o1000000;
const O_CLOEXEC: u32 = 0o2000000;
const O_SYNC_BIT: u32 = 0o4000000;
const EVENT_F_BITS: u32 = O_ACCMODE | O_APPEND | O_NONBLOCK | O_SYNC_BIT | O_DSYNC | O_CLOEXEC | O_LARGEFILE | O_NOATIME;

// fanotify_mark の flags
const FAN_MARK_ADD: u32 = 0x1;
const FAN_MARK_REMOVE: u32 = 0x2;
const FAN_MARK_DONT_FOLLOW: u32 = 0x4;
const FAN_MARK_ONLYDIR: u32 = 0x8;
const FAN_MARK_MOUNT: u32 = 0x10;
const FAN_MARK_IGNORED_MASK: u32 = 0x20;
const FAN_MARK_IGNORED_SURV_MODIFY: u32 = 0x40;
const FAN_MARK_FLUSH: u32 = 0x80;
const FAN_MARK_FILESYSTEM: u32 = 0x100;
const FAN_MARK_EVICTABLE: u32 = 0x200;
const FAN_MARK_IGNORE: u32 = 0x400;
const FAN_MARK_MNTNS: u32 = 0x110;
const TYPE_BITS: u32 = FAN_MARK_MOUNT | FAN_MARK_FILESYSTEM;
const CMD_BITS: u32 = FAN_MARK_ADD | FAN_MARK_REMOVE | FAN_MARK_FLUSH;
const IGNORE_BITS: u32 = FAN_MARK_IGNORED_MASK | FAN_MARK_IGNORE;
const MARK_FLAGS: u32 = TYPE_BITS | CMD_BITS | FAN_MARK_DONT_FOLLOW | FAN_MARK_ONLYDIR | IGNORE_BITS | FAN_MARK_IGNORED_SURV_MODIFY | FAN_MARK_EVICTABLE;

// できごと (inotify の IN_* と同じ番号)
pub const FAN_ACCESS: u32 = 0x1;
pub const FAN_MODIFY: u32 = 0x2;
const FAN_ATTRIB: u32 = 0x4;
const FAN_CLOSE_WRITE: u32 = 0x8;
const FAN_CLOSE_NOWRITE: u32 = 0x10;
pub const FAN_OPEN: u32 = 0x20;
const FAN_MOVED_FROM: u32 = 0x40;
const FAN_MOVED_TO: u32 = 0x80;
const FAN_CREATE: u32 = 0x100;
const FAN_DELETE: u32 = 0x200;
const FAN_DELETE_SELF: u32 = 0x400;
const FAN_MOVE_SELF: u32 = 0x800;
const FAN_OPEN_EXEC: u32 = 0x1000;
const FAN_Q_OVERFLOW: u32 = 0x4000;
const FAN_FS_ERROR: u32 = 0x8000;
const FAN_OPEN_PERM: u32 = 0x10000;
const FAN_ACCESS_PERM: u32 = 0x20000;
const FAN_OPEN_EXEC_PERM: u32 = 0x40000;
const FAN_PRE_ACCESS: u32 = 0x100000;
const FAN_MNT_ATTACH: u32 = 0x0100_0000;
const FAN_MNT_DETACH: u32 = 0x0200_0000;
const FAN_EVENT_ON_CHILD: u32 = 0x0800_0000;
const FAN_RENAME: u32 = 0x1000_0000;
const FAN_ONDIR: u32 = 0x4000_0000;
const CLOSE: u32 = FAN_CLOSE_WRITE | FAN_CLOSE_NOWRITE;
const PATH_EVENTS: u32 = FAN_ACCESS | FAN_MODIFY | CLOSE | FAN_OPEN | FAN_OPEN_EXEC;
const DIRENT_EVENTS: u32 = FAN_MOVED_FROM | FAN_MOVED_TO | FAN_CREATE | FAN_DELETE | FAN_RENAME;
const INODE_EVENTS: u32 = DIRENT_EVENTS | FAN_ATTRIB | FAN_MOVE_SELF | FAN_DELETE_SELF;
const MOUNT_EVENTS: u32 = FAN_MNT_ATTACH | FAN_MNT_DETACH;
const EVENTS: u32 = PATH_EVENTS | INODE_EVENTS | FAN_FS_ERROR | MOUNT_EVENTS;
const PRE_CONTENT_EVENTS: u32 = FAN_PRE_ACCESS;
const PERM_EVENTS: u32 = FAN_OPEN_PERM | FAN_ACCESS_PERM | FAN_OPEN_EXEC_PERM | PRE_CONTENT_EVENTS;
const FD_EVENTS: u32 = PATH_EVENTS | PERM_EVENTS;
const EVENT_FLAGS: u32 = FAN_EVENT_ON_CHILD | FAN_ONDIR;
const DIRONLY_BITS: u32 = DIRENT_EVENTS | EVENT_FLAGS;
const ALL_EVENTS: u32 = EVENTS | PERM_EVENTS | FAN_Q_OVERFLOW;
const OUTGOING: u32 = EVENTS | PERM_EVENTS | FAN_Q_OVERFLOW | FAN_ONDIR;

// 許しの答え (write)
const FAN_ALLOW: u32 = 0x1;
const FAN_DENY: u32 = 0x2;
const FAN_AUDIT: u32 = 0x10;
const FAN_INFO: u32 = 0x20;
const FAN_NOFD: i32 = -1;

/// struct fanotify_event_metadata の大きさ
const META_LEN: usize = 24;
/// FAN_REPORT_PIDFD の情報 (struct fanotify_event_info_pidfd: 種類 4、大きさ 8、pidfd) の大きさ
const PIDFD_INFO_LEN: usize = 8;
const FAN_EVENT_INFO_TYPE_PIDFD: u8 = 4;
/// マウントのできごとの情報 (struct fanotify_event_info_mnt: 種類 7、大きさ 16、マウントの番号 (u64)) の大きさ
const MNT_INFO_LEN: usize = 16;
const FAN_EVENT_INFO_TYPE_MNT: u8 = 7;
/// 中身の前の許しの情報 (struct fanotify_event_info_range: 種類 6、大きさ 24、offset と count (u64)) の大きさ
const RANGE_INFO_LEN: usize = 24;
const FAN_EVENT_INFO_TYPE_RANGE: u8 = 6;
/// pidfd を作れなかった: プロセスがもういない (FAN_NOPIDFD) か、ほかのわけ (FAN_EPIDFD)
const FAN_NOPIDFD: i32 = -1;
/// FID の情報の種類 (struct fanotify_event_info_header の info_type)
const INFO_FID: u8 = 1;
const INFO_DFID_NAME: u8 = 2;
const INFO_DFID: u8 = 3;
const INFO_OLD_DFID_NAME: u8 = 10;
const INFO_NEW_DFID_NAME: u8 = 12;
/// struct fanotify_event_info_fid (見出し 4 と fsid 8) と struct file_handle (8) の大きさ
const FID_HDR_LEN: usize = 20;
const FAN_EPIDFD: i32 = -2;
const ESRCH: i64 = 3;

// 印の中のしるし (fdinfo の mflags には FAN_MARK_* で)
const M_SURV: u32 = 1;
const M_NOIREF: u32 = 2;
const M_HAS_IGNORE_FLAGS: u32 = 4;

/// ためておくできごとの数 (fanotify_init のときのものをグループが使う。/proc/sys/fs/fanotify/max_queued_events: sysctl.rs)
pub static MAX_QUEUED: AtomicUsize = AtomicUsize::new(16384);
/// 1 人 (euid) が作れるグループの数 (max_user_groups)
pub static MAX_GROUPS: AtomicUsize = AtomicUsize::new(128);
/// 1 人 (euid) が置ける印の数 (max_user_marks。FAN_UNLIMITED_MARKS のグループは数えない)
pub static MAX_MARKS: AtomicUsize = AtomicUsize::new(8192);

/// 置いてある印の数 (0 ならできごとはすぐ戻る)
static MARKS: AtomicUsize = AtomicUsize::new(0);
/// MODIFY を待つ印 (書くと消える無視の印も) の数 (modify_watched)
static MODIFY: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Obj {
    /// inode (InodeRef::id)。fd で置いた、inode のないもの (パイプなど) は (usize::MAX, st_ino)
    Inode((usize, u64)),
    /// マウントの番号
    Mount(u64),
    /// ファイルシステム (InodeRef::id の .0)
    Sb(usize),
    /// マウントの namespace (inode の番号。マウントの知らせのグループ)
    MntNs(u64),
}

struct Mark {
    obj: Obj,
    mask: u32,
    ignore: u32,
    flags: u32,
    /// fdinfo のための inode (inode の印。持っているあいだ inode は残る: Linux の印の iref)
    ino: Option<InodeRef>,
    /// fdinfo の ino と sdev (inode のないもの)
    stat: (u64, u32),
    /// FID のグループの印: 置いたときのファイルシステムの f_fsid (Linux の fanotify_mark の fsid。知らせる fsid はこれ)
    fsid: u64,
}

/// ためたできごと
struct Event {
    mask: u32,
    /// できごとを起こしたプロセス (FAN_REPORT_TID ならスレッド)。FAN_Q_OVERFLOW は 0
    pid: u32,
    /// そのファイル (inode と開いたときのパス) とマウント。FAN_Q_OVERFLOW は None
    obj: Option<(InodeRef, Spot)>,
    /// マウントの番号 (マウントのできごと (MOUNT_EVENTS) は知らせる番号: vfs::unique_mnt_id のもの)
    mnt: u64,
    /// 許しを待つできごとなら、待っているプロセスと分けあう答え
    perm: Option<Rc<Perm>>,
    /// FID のグループのもの: fsid と知らせる中身 (obj は None)
    fid: Option<Fid>,
}

/// ファイルハンドル (種類, 中身)
type Fh = (i32, Vec<u8>);

/// FID で知らせる中身 (Linux の fanotify_fid_event と fanotify_name_event)
#[derive(PartialEq)]
enum Info {
    /// 1 つのもの
    Fid(Fh),
    /// ディレクトリと名前 (名前を変えたものは新しいディレクトリと名前も)、それから子
    Name { dir: Option<Fh>, name: String, dir2: Option<(Fh, String)>, child: Option<Fh> },
}

#[derive(PartialEq)]
struct Fid {
    fsid: u64,
    info: Info,
}

/// 許しを待つできごとの、いまの形と答え (Linux の struct fanotify_perm_event の state と response と fd)
struct Perm {
    state: Cell<u8>,
    /// 答え (FAN_ALLOW か FAN_DENY と FAN_AUDIT、FAN_DENY の errno は上の 8 ビット)
    response: Cell<u32>,
    /// FAN_INFO でついてきた struct fanotify_response_info_audit_rule (種類、規則の番号、subj_trust、obj_trust)
    rule: Cell<(u8, u32, u32, u32)>,
    /// 読む人に渡した fd (答えの write はこれで探す)
    fd: Cell<i32>,
    /// 中身の前の許し (FAN_PRE_ACCESS) の、ファイルのどこか (offset, count)
    range: Option<(u64, u64)>,
}

/// ためてある (読まれる前)
const P_QUEUED: u8 = 0;
/// 読まれて、答えを待っている (グループの access に)
const P_REPORTED: u8 = 1;
const P_ANSWERED: u8 = 2;
/// 待っていたプロセスが kill された (答えが来たら捨てるだけ)
const P_CANCELED: u8 = 3;

impl Perm {
    fn new(range: Option<(u64, u64)>) -> Rc<Perm> {
        Rc::new(Perm { state: Cell::new(P_QUEUED), response: Cell::new(0), rule: Cell::new((0, 0, 0, 0)), fd: Cell::new(FAN_NOFD), range })
    }

    /// 待っているプロセスが眠る印
    fn chan(self: &Rc<Perm>) -> usize {
        Rc::as_ptr(self) as usize
    }

    /// 答えて、待っているプロセスを起こす (Linux の finish_permission_event)
    fn answer(self: &Rc<Perm>, response: u32) {
        if self.state.get() == P_CANCELED {
            return;
        }
        self.response.set(response);
        self.state.set(P_ANSWERED);
        proc::wakeup(self.chan());
    }
}

pub struct Group {
    flags: u32,
    /// CAP_SYS_ADMIN なしに作った (FID でだけ作れる: pid は自分のものだけ、fd はなし、マウントとファイルシステムの印は
    /// 置けない。Linux の FANOTIFY_UNPRIV)
    unpriv: bool,
    /// 知らせの fd を開く口 (event_f_flags に O_LARGEFILE を足したもの)
    f_flags: u32,
    /// FAN_CLASS_* (0 notif、4 content、8 pre-content)
    class: u32,
    /// 新しいものが先 (fdinfo の順。Linux の group->marks_list の list_add)
    marks: Vec<Mark>,
    queue: VecDeque<Event>,
    max_events: usize,
    /// FAN_Q_OVERFLOW がためてある
    overflowed: bool,
    /// 作った人 (max_user_groups と max_user_marks を数える)
    euid: u32,
    /// ためたできごとの数 (epoll の EPOLLET が新しいできごとを知るため)
    generation: u64,
    /// 読まれて答えを待っている、許しを待つできごと (Linux の fanotify_data.access_list)
    access: Vec<Rc<Perm>>,
}

pub type GroupRef = Rc<RefCell<Group>>;

/// 印 1 つが待つもの (Linux の fsnotify_calc_mask): 書くと消える無視の印があれば MODIFY も、無視するものも (子のできごとを
/// 親が気づけるように)
fn calc_mask(m: &Mark) -> u32 {
    if m.ignore & ALL_EVENTS == 0 {
        return m.mask;
    }
    m.mask | m.ignore | if m.flags & M_SURV == 0 { FAN_MODIFY } else { 0 }
}

/// 印の待つもの (calc_mask) のぶん、大きなロックなしの道を切る数を足す (add) か引く (inotify::count と同じもの)。足すのは
/// 印を置く前、引くのは外したあと
fn count(mask: u32, add: bool) {
    let f = |a: &AtomicUsize, bits: u32| {
        if mask & bits != 0 {
            if add {
                a.fetch_add(1, SeqCst);
            } else {
                a.fetch_sub(1, SeqCst);
            }
        }
    };
    f(&crate::vfs::notify::ACCESS_WATCHED, FAN_ACCESS | FAN_ACCESS_PERM | FAN_PRE_ACCESS);
    // 中身の前の許しは、開いたときに口ごとに決める (OpenFile::hsm) ので、大きなロックなしの開く・書くもしない
    f(&file::OPEN_WATCHED, FAN_OPEN | CLOSE | FAN_OPEN_PERM | FAN_OPEN_EXEC | FAN_OPEN_EXEC_PERM | FAN_PRE_ACCESS);
    f(&file::MODIFY_WATCHED, FAN_MODIFY | FAN_PRE_ACCESS);
    f(&MODIFY, FAN_MODIFY | FAN_PRE_ACCESS);
    f(&crate::vfs::notify::PRE_WATCHED, FAN_PRE_ACCESS);
    // 作る・消すの FID のできごと (大きなロックなしの作る・消す (fastdir.rs) はしない)
    f(&crate::vfs::notify::NAME_WATCHED, FAN_CREATE | FAN_DELETE | FAN_ATTRIB | FAN_DELETE_SELF);
}

/// これから mask を待つ: 大きなロックなしの道 (読む、書く、開く・閉じるの棚) を先に切る
fn prepare(mask: u32) {
    if mask & (FAN_MODIFY | FAN_PRE_ACCESS) != 0 {
        crate::vm::write_permits_revoke();
    }
    count(mask, true);
    if mask & (FAN_OPEN | CLOSE | FAN_OPEN_PERM | FAN_PRE_ACCESS) != 0 {
        file::shelf_flush_all();
    }
    drop(crate::smp::fs_lock());
}

impl Drop for Group {
    /// 閉じた (Linux の fanotify_release): 印を外し、答えを待っている許しのできごと (読まれたものもまだのものも) は
    /// FAN_ALLOW で答える
    fn drop(&mut self) {
        for m in &self.marks {
            count(calc_mask(m), false);
            mark_count(self.class, false);
        }
        for p in core::mem::take(&mut self.access) {
            p.answer(FAN_ALLOW);
        }
        for e in &self.queue {
            if let Some(p) = &e.perm {
                p.answer(FAN_ALLOW);
            }
        }
    }
}

/// 印の数 (MARKS と、許しを待てるグループのものは vfs::notify::PERM_WATCHED) を足すか引く
fn mark_count(class: u32, add: bool) {
    let f = |a: &AtomicUsize| {
        if add {
            a.fetch_add(1, SeqCst);
        } else {
            a.fetch_sub(1, SeqCst);
        }
    };
    f(&MARKS);
    if class != 0 {
        f(&vfs::notify::PERM_WATCHED);
    }
}

/// 生きているグループ
static LIST: Bkl<Vec<Weak<RefCell<Group>>>> = Bkl::new(Vec::new());

#[track_caller]
fn list() -> &'static mut Vec<Weak<RefCell<Group>>> {
    LIST.get()
}

fn groups() -> Vec<GroupRef> {
    list().iter().filter_map(|w| w.upgrade()).collect()
}

/// 眠って待つときと poll の印
pub fn chan(g: &GroupRef) -> usize {
    Rc::as_ptr(g) as usize
}

/// fanotify_init(flags, event_f_flags) (Linux の順で見る)
pub fn init(flags: u32, event_f_flags: u32) -> Result<i64, i64> {
    let cred = crate::cred::current();
    let fid_mode = flags & FID_BITS;
    let class = flags & CLASS_BITS;
    let mut unpriv = false;
    if !cred.capable(crate::cred::CAP_SYS_ADMIN) {
        // root でなければ、FID かマウントの知らせでだけ (許しを待つもの、TID、PIDFD、限りなしはだめ)
        if flags & ADMIN_INIT_FLAGS != 0 || flags & (FID_BITS | FAN_REPORT_MNT) == 0 {
            return Err(-EPERM);
        }
        unpriv = true;
    }
    if flags & !(INIT_FLAGS | FAN_ENABLE_AUDIT) != 0 {
        return Err(crate::why::inval());
    }
    // マウントの知らせは inode のできごとといっしょにしない
    if flags & FAN_REPORT_MNT != 0 && (class != 0 || flags & (FID_BITS | FAN_REPORT_FD_ERROR) != 0) {
        return Err(crate::why::inval());
    }
    if event_f_flags & !EVENT_F_BITS != 0 || event_f_flags & O_ACCMODE == O_ACCMODE {
        return Err(crate::why::inval());
    }
    if fid_mode != 0 && class != 0 {
        return Err(crate::why::inval());
    }
    // 子の名前は親の FID といっしょに (NAME には DIR_FID)。TARGET_FID には NAME と FID
    if fid_mode & FAN_REPORT_NAME != 0 && fid_mode & FAN_REPORT_DIR_FID == 0 {
        return Err(crate::why::inval());
    }
    if fid_mode & FAN_REPORT_TARGET_FID != 0 && (fid_mode & FAN_REPORT_NAME == 0 || fid_mode & FAN_REPORT_FID == 0) {
        return Err(crate::why::inval());
    }
    let euid = cred.euid;
    let l = list();
    l.retain(|w| w.strong_count() > 0);
    if l.iter().filter_map(|w| w.upgrade()).filter(|g| g.borrow().euid == euid).count() >= MAX_GROUPS.load(Relaxed) {
        return Err(-EMFILE);
    }
    if class == CLASS_BITS {
        return Err(crate::why::inval());
    }
    let max_events = if flags & FAN_UNLIMITED_QUEUE != 0 { usize::MAX } else { MAX_QUEUED.load(Relaxed) };
    if flags & FAN_ENABLE_AUDIT != 0 && !cred.capable(crate::cred::CAP_AUDIT_WRITE) {
        return Err(-EPERM);
    }
    let g = Rc::new(RefCell::new(Group {
        flags: flags & (INIT_FLAGS | FAN_ENABLE_AUDIT),
        unpriv,
        f_flags: event_f_flags | O_LARGEFILE,
        class,
        marks: Vec::new(),
        queue: VecDeque::new(),
        max_events,
        overflowed: false,
        euid,
        generation: 0,
        access: Vec::new(),
    }));
    l.push(Rc::downgrade(&g));
    let fl = file::O_RDWR | if flags & FAN_NONBLOCK != 0 { file::O_NONBLOCK } else { 0 };
    let fd = proc::current().files().add(file::new(Kind::Ops(Rc::new(FanotifyFile(g))), fl), flags & FAN_CLOEXEC != 0, 0)?;
    Ok(fd as i64)
}

fn of_fd(fd: i32) -> Result<GroupRef, i64> {
    let f = proc::current().files().get(fd as u32 as u64).cloned().ok_or(-EBADF)?;
    let f = f.borrow();
    match f.kind.ops::<FanotifyFile>() {
        Some(g) => Ok(g.0.clone()),
        _ => Err(crate::why::inval()),
    }
}

/// 印を置くもの: (inode があれば inode と開いたパス, inode のないものの st_ino と st_dev)
type Target = (Option<(InodeRef, String)>, (u64, u32));

/// fanotify_find_path: pathname が NULL なら dirfd のもの、でなければ dirfd からたどる。見張るには読めること
fn find(dfd: i32, pathp: usize, flags: u32) -> Result<Target, i64> {
    let target: Target = if pathp == 0 {
        let f = crate::sysfile::file_of(dfd as u32 as u64)?;
        let b = f.borrow();
        match &b.kind {
            Kind::Inode(i, p) => {
                if flags & FAN_MARK_ONLYDIR != 0 && !i.meta().is_dir() {
                    return Err(-ENOTDIR);
                }
                (Some((i.clone(), p.here().trim_start_matches('/').into())), (0, 0))
            }
            _ => {
                if flags & FAN_MARK_ONLYDIR != 0 {
                    return Err(-ENOTDIR);
                }
                let st = b.stat();
                (None, (st.ino, st.dev as u32))
            }
        }
    } else {
        let path = crate::sysfile::user_str(pathp)?;
        if path.is_empty() {
            return Err(-ENOENT);
        }
        let nofollow = if flags & FAN_MARK_DONT_FOLLOW != 0 { 0x100 } else { 0 };
        let (full, ino) = crate::sysfile::at_full(dfd as i64, &path, nofollow)?;
        if flags & FAN_MARK_ONLYDIR != 0 && !ino.meta().is_dir() {
            return Err(-ENOTDIR);
        }
        (Some((ino, full)), (0, 0))
    };
    if let Some((i, _)) = &target.0 {
        vfs::may(i, &i.meta(), crate::cred::current(), crate::cred::R)?;
    }
    Ok(target)
}

/// だれかが書く口で開いているか (Linux の inode_is_open_for_write)
fn open_for_write(id: (usize, u64)) -> bool {
    let mut found = false;
    proc::each_open_file(|f| {
        if let Kind::Inode(i, _) = &f.kind
            && i.id() == id
            && f.writable()
        {
            found = true;
        }
    });
    found
}

/// fanotify_mark(fd, flags, mask, dirfd, pathname) (Linux の do_fanotify_mark の順で見る)
pub fn mark(fd: i32, flags: u32, mask64: u64, dfd: i32, pathp: usize) -> Result<i64, i64> {
    if mask64 >> 32 != 0 || flags & !MARK_FLAGS != 0 {
        return Err(crate::why::inval());
    }
    let mtype = flags & TYPE_BITS;
    let cmd = flags & CMD_BITS;
    let mut mask = mask64 as u32;
    match cmd {
        FAN_MARK_ADD | FAN_MARK_REMOVE if mask == 0 => return Err(crate::why::inval()),
        FAN_MARK_ADD | FAN_MARK_REMOVE => {}
        FAN_MARK_FLUSH if flags & !(TYPE_BITS | FAN_MARK_FLUSH) != 0 => {
            return Err(crate::why::inval());
        }
        FAN_MARK_FLUSH => {}
        _ => return Err(crate::why::inval()),
    }
    if mask & !(EVENTS | EVENT_FLAGS | PERM_EVENTS) != 0 {
        return Err(crate::why::inval());
    }
    let ignore = flags & IGNORE_BITS;
    if ignore == IGNORE_BITS {
        return Err(crate::why::inval());
    }
    // 古い無視の印 (IGNORED_MASK) では ONDIR と EVENT_ON_CHILD は効かない
    let mut umask = 0;
    if ignore == FAN_MARK_IGNORED_MASK {
        mask &= !EVENT_FLAGS;
        umask = EVENT_FLAGS;
    }
    let g = of_fd(fd)?;
    let (gflags, unpriv, class) = {
        let b = g.borrow();
        (b.flags, b.unpriv, b.class)
    };
    // マウントの知らせはマウントの namespace の印で
    if gflags & FAN_REPORT_MNT != 0 {
        if mask & !MOUNT_EVENTS != 0 || mtype != FAN_MARK_MNTNS {
            return Err(crate::why::inval());
        }
    } else if mask & MOUNT_EVENTS != 0 || mtype == FAN_MARK_MNTNS {
        return Err(crate::why::inval());
    }
    // root でないものは inode の印だけ
    if (!crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN) || unpriv) && mtype != 0 {
        return Err(-EPERM);
    }
    if mask & PERM_EVENTS != 0 && class == 0 {
        return Err(crate::why::inval());
    }
    if mask & PRE_CONTENT_EVENTS != 0 && class == FAN_CLASS_CONTENT {
        return Err(crate::why::inval());
    }
    // 中身の前の許しはディレクトリには知らせない (Linux の fanotify_mark: ONDIR といっしょは EINVAL)
    if mask & PRE_CONTENT_EVENTS != 0 && mask & FAN_ONDIR != 0 {
        return Err(crate::why::inval());
    }
    if mask & FAN_FS_ERROR != 0 && mtype != FAN_MARK_FILESYSTEM {
        return Err(crate::why::inval());
    }
    // 追い出せる印は inode のものだけ
    if flags & FAN_MARK_EVICTABLE != 0 && mtype != 0 {
        return Err(crate::why::inval());
    }
    // fd を渡せない (パスのない) できごとは FID で、マウントの印でないものに
    let fid_mode = gflags & FID_BITS;
    if mask & !(FD_EVENTS | MOUNT_EVENTS | EVENT_FLAGS) != 0 && (fid_mode == 0 || mtype == FAN_MARK_MOUNT) {
        return Err(crate::why::inval());
    }
    if mask & FAN_RENAME != 0 && fid_mode & FAN_REPORT_NAME == 0 {
        return Err(crate::why::inval());
    }
    if cmd == FAN_MARK_FLUSH {
        flush(&g, mtype);
        return Ok(0);
    }
    let (target, other) = find(dfd, pathp, flags)?;
    let is_dir = target.as_ref().is_some_and(|(i, _)| i.meta().is_dir());
    if cmd == FAN_MARK_ADD {
        // 中身の前の許しは、HSM を許すファイルシステム (Linux の SB_I_ALLOW_HSM: ext4、xfs、btrfs、bcachefs。aios は
        // ext4) のものだけ。ほか (tmpfs、パイプ) は EOPNOTSUPP
        if mask & PRE_CONTENT_EVENTS != 0 && !target.as_ref().is_some_and(|(i, _)| allow_hsm(i)) {
            return Err(-EOPNOTSUPP);
        }
        // マウントとファイルシステムの印は、名前のないもの (パイプなど: Linux の SB_NOUSER) には置けない
        if mtype != 0 && target.is_none() {
            return Err(crate::why::inval());
        }
        // 新しい書きかた (TARGET_FID、RENAME、FAN_MARK_IGNORE) では、ディレクトリでない inode にディレクトリだけのものは ENOTDIR
        let strict = gflags & FAN_REPORT_TARGET_FID != 0 || mask & FAN_RENAME != 0 || flags & FAN_MARK_IGNORE != 0;
        if strict && mtype == 0 && !is_dir && mask & DIRONLY_BITS != 0 {
            return Err(-ENOTDIR);
        }
        // FAN_MARK_IGNORE は、ディレクトリ・マウント・ファイルシステムには SURV_MODIFY といっしょに
        if ignore == FAN_MARK_IGNORE && flags & FAN_MARK_IGNORED_SURV_MODIFY == 0 && (mtype != 0 || is_dir) {
            return Err(if mtype == 0 { -EISDIR } else { crate::why::inval() });
        }
    }
    // FID のグループ (Linux の fanotify_test_fsid と fanotify_test_fid): f_fsid が 0 のファイルシステムと、ハンドルを
    // 解けないファイルシステムには inode の印だけ (ENODEV、EOPNOTSUPP)
    let mut fsid = 0;
    if fid_mode != 0
        && let Some((i, _)) = &target
    {
        fsid = fsid_of(i)?;
        if mtype != 0 && fsid == 0 {
            return Err(-ENODEV);
        }
        if mtype != 0 && !i.can_decode_fh().0 {
            return Err(-EOPNOTSUPP);
        }
    }
    let obj = match (mtype, &target) {
        (0, Some((i, _))) => Obj::Inode(i.id()),
        (0, None) => Obj::Inode((usize::MAX, other.0)),
        (FAN_MARK_MOUNT, Some((_, p))) => Obj::Mount(vfs::mount_of(p.trim_start_matches('/')).0),
        // マウントの namespace の印は nsfs のもの (/proc/PID/ns/mnt) に。ほかは EINVAL (Linux の mnt_ns_from_dentry)
        (FAN_MARK_MNTNS, Some((i, _))) => Obj::MntNs(crate::ns::mnt_ns_of(i).ok_or_else(crate::why::inval)?.id),
        (_, Some((i, _))) => Obj::Sb(i.id().0),
        _ => return Err(crate::why::inval()),
    };
    // マウント、ファイルシステム、ディレクトリでないものの印には EVENT_ON_CHILD はいらない
    if mtype != 0 || !is_dir {
        mask &= !FAN_EVENT_ON_CHILD;
        umask = FAN_EVENT_ON_CHILD;
        // 親の FID を知らせるグループは、ディレクトリでないもののできごとを、入っているディレクトリと名前つきで受けとる
        if fid_mode & FAN_REPORT_DIR_FID != 0 && cmd == FAN_MARK_ADD && ignore == 0 {
            mask |= FAN_EVENT_ON_CHILD;
        }
    }
    match cmd {
        FAN_MARK_ADD => {
            // 見はらせないファイルシステム (Linux の FS_DISALLOW_NOTIFY)。マウントの namespace の印は別
            if !matches!(obj, Obj::MntNs(_)) && target.as_ref().is_some_and(|(i, _)| crate::nullfs::is(i)) {
                return Err(crate::why::inval());
            }
            // 書く口で開いているものには、書くと消える無視の印は置かない (Linux もだまって 0)
            if ignore != 0
                && flags & FAN_MARK_IGNORED_SURV_MODIFY == 0
                && let Obj::Inode(id) = obj
                && id.0 != usize::MAX
                && open_for_write(id)
            {
                return Ok(0);
            }
            add(&g, obj, mask, flags, target.map(|(i, _)| i), other, fsid)
        }
        _ => remove(&g, obj, mask, flags, umask),
    }
}

/// 中身の前の許しを置けるファイルシステム (Linux の SB_I_ALLOW_HSM): ext4
fn allow_hsm(i: &InodeRef) -> bool {
    const EXT4_SUPER_MAGIC: u64 = 0xef53;
    vfs::statfs(i).is_ok_and(|b| u64::from_le_bytes(b[0..8].try_into().unwrap()) == EXT4_SUPER_MAGIC)
}

/// 印の flags (mflags) を、Linux の fanotify_mark_user_flags の形に
fn user_flags(m: &Mark) -> u32 {
    (if m.flags & M_SURV != 0 { FAN_MARK_IGNORED_SURV_MODIFY } else { 0 })
        | (if m.flags & M_NOIREF != 0 { FAN_MARK_EVICTABLE } else { 0 })
        | (if m.flags & M_HAS_IGNORE_FLAGS != 0 { FAN_MARK_IGNORE } else { 0 })
}

fn add(g: &GroupRef, obj: Obj, mask: u32, flags: u32, ino: Option<InodeRef>, other: (u64, u32), fsid: u64) -> Result<i64, i64> {
    let ignore = flags & IGNORE_BITS;
    let (euid, unlimited) = {
        let b = g.borrow();
        (b.euid, b.flags & FAN_UNLIMITED_MARKS != 0)
    };
    let exists = g.borrow().marks.iter().any(|m| m.obj == obj);
    if !exists {
        // 1 人の印の数 (限りなしのグループのものは数えない)
        if !unlimited {
            let n: usize = groups().iter().map(|g| g.borrow()).filter(|b| b.euid == euid && b.flags & FAN_UNLIMITED_MARKS == 0).map(|b| b.marks.len()).sum();
            if n >= MAX_MARKS.load(Relaxed) {
                return Err(-ENOSPC);
            }
        }
        let stat = match &ino {
            Some(i) => {
                let (ma, mi) = vfs::fs_dev(i.id().0);
                (i.id().1, ma << 20 | mi)
            }
            None => other,
        };
        let m = Mark { obj, mask: 0, ignore: 0, flags: if flags & FAN_MARK_EVICTABLE != 0 { M_NOIREF } else { 0 }, ino, stat, fsid };
        mark_count(g.borrow().class, true);
        g.borrow_mut().marks.insert(0, m);
    }
    let b = g.borrow();
    let i = b.marks.iter().position(|m| m.obj == obj).unwrap();
    let old = &b.marks[i];
    // いまの印と合わないもの (Linux の fanotify_may_update_existing_mark)
    if flags & FAN_MARK_EVICTABLE != 0 && old.flags & M_NOIREF == 0 {
        return Err(-EEXIST);
    }
    if flags & FAN_MARK_IGNORED_MASK != 0 && old.flags & M_HAS_IGNORE_FLAGS != 0 {
        return Err(-EEXIST);
    }
    if flags & FAN_MARK_IGNORE != 0 && flags & FAN_MARK_IGNORED_SURV_MODIFY == 0 && old.flags & M_SURV != 0 {
        return Err(-EEXIST);
    }
    if (mask | old.mask) & PRE_CONTENT_EVENTS != 0 && (mask | old.mask) & FAN_ONDIR != 0 {
        return Err(-EEXIST);
    }
    let before = calc_mask(old);
    let mut new = Mark { obj, mask: old.mask, ignore: old.ignore, flags: old.flags, ino: None, stat: old.stat, fsid: old.fsid };
    if ignore == 0 {
        new.mask |= mask;
    } else {
        new.ignore |= mask;
    }
    if ignore == FAN_MARK_IGNORE {
        new.flags |= M_HAS_IGNORE_FLAGS;
    }
    if ignore != 0 && flags & FAN_MARK_IGNORED_SURV_MODIFY != 0 {
        new.flags |= M_SURV;
    }
    // 追い出せない印にはできる (逆はだめ)
    if flags & FAN_MARK_EVICTABLE == 0 {
        new.flags &= !M_NOIREF;
    }
    let after = calc_mask(&new);
    drop(b);
    prepare(after);
    let mut b = g.borrow_mut();
    let m = &mut b.marks[i];
    (m.mask, m.ignore, m.flags) = (new.mask, new.ignore, new.flags);
    drop(b);
    count(before, false);
    Ok(0)
}

fn remove(g: &GroupRef, obj: Obj, mask: u32, flags: u32, umask: u32) -> Result<i64, i64> {
    let mut b = g.borrow_mut();
    let i = b.marks.iter().position(|m| m.obj == obj).ok_or(-ENOENT)?;
    let mask = mask & !umask;
    let m = &mut b.marks[i];
    let before = calc_mask(m);
    if flags & IGNORE_BITS == 0 {
        m.mask &= !mask;
    } else {
        m.ignore &= !mask;
    }
    let after = calc_mask(m);
    // のこりが ONDIR だけでも印はのこす (あとで足せるように)。umask のものだけになったら消す
    let destroy = (m.mask | m.ignore) & !umask == 0;
    if destroy {
        b.marks.remove(i);
        mark_count(b.class, false);
    } else {
        count(after, true);
    }
    drop(b);
    count(before, false);
    Ok(0)
}

/// FAN_MARK_FLUSH: その種類の印をみな外す
fn flush(g: &GroupRef, mtype: u32) {
    let mut b = g.borrow_mut();
    let class = b.class;
    b.marks.retain(|m| {
        let keep = !matches!(
            (mtype, m.obj),
            (0, Obj::Inode(_)) | (FAN_MARK_MOUNT, Obj::Mount(_)) | (FAN_MARK_FILESYSTEM, Obj::Sb(_)) | (FAN_MARK_MNTNS, Obj::MntNs(_))
        );
        if !keep {
            count(calc_mask(m), false);
            mark_count(class, false);
        }
        keep
    });
}

/// 置いた印が待つもの (Linux の fsnotify_mask_applicable): ディレクトリのできごとには ONDIR、子のできごとには EVENT_ON_CHILD
fn applicable(mask: u32, is_dir: bool, child: bool) -> bool {
    !(is_dir && mask & FAN_ONDIR == 0) && !(child && mask & FAN_EVENT_ON_CHILD == 0)
}

/// 無視の印の、ONDIR と EVENT_ON_CHILD の効きかた (Linux の fsnotify_ignore_mask): FAN_MARK_IGNORE で置いたものは
/// その印のとおり。古い IGNORED_MASK は、ディレクトリにはいつも、子には親が子を見ていれば
fn ignore_flags(m: &Mark) -> u32 {
    if m.flags & M_HAS_IGNORE_FLAGS != 0 {
        return m.ignore;
    }
    ((m.ignore | FAN_ONDIR) & !FAN_EVENT_ON_CHILD) | (m.mask & FAN_EVENT_ON_CHILD)
}

/// このできごとで無視するもの (Linux の fsnotify_effective_ignore_mask)
fn effective_ignore(m: &Mark, is_dir: bool, child: bool) -> u32 {
    let ig = m.ignore & ALL_EVENTS;
    if ig == 0 {
        return 0;
    }
    if !is_dir && !child {
        return ig;
    }
    let ig = ignore_flags(m);
    if !applicable(ig, is_dir, child) {
        return 0;
    }
    ig & ALL_EVENTS
}

#[derive(Clone, Copy, PartialEq)]
enum Ty {
    Inode,
    Parent,
    Other,
}

/// できごとの起きたところ (Linux の fsnotify が印を探すもと): inode、マウント、子を見ている親
struct Place {
    id: (usize, u64),
    is_dir: bool,
    mnt: Option<u64>,
    /// 子のこのできごとを待っている親 (どのグループの印でも: Linux の fsnotify_inode_watches_children)
    parent: Option<(usize, u64)>,
}

impl Place {
    /// path は開いたときのパス (先頭 / なし。なければ inode のできごと: マウントと親の印は見ない)
    fn of(path: Option<&str>, ino: &InodeRef, ev: u32, all: &[GroupRef]) -> Place {
        let id = ino.id();
        let mnt = path.map(|p| vfs::mount_of(p).0);
        // 親 (子を見ている印のあるディレクトリ): ほかのものを見ている inode の印が、子を見ていそうなときだけ探す
        let maybe_parent =
            all.iter().any(|g| g.borrow().marks.iter().any(|m| matches!(m.obj, Obj::Inode(o) if o != id) && calc_mask(m) & FAN_EVENT_ON_CHILD != 0));
        let parent = match path {
            Some(p) if maybe_parent => vfs::notify::parent(p).map(|(d, _)| d.id()),
            _ => None,
        };
        let parent = parent.filter(|pid| {
            let pm = all.iter().fold(0, |a, g| g.borrow().marks.iter().filter(|m| m.obj == Obj::Inode(*pid)).fold(a, |a, m| a | calc_mask(m)));
            pm & FAN_EVENT_ON_CHILD != 0 && pm & ev != 0
        });
        Place { id, is_dir: ino.meta().is_dir(), mnt, parent }
    }

    /// グループの印のうち、このできごとに当たるもの (何番めの印と、どこに置いたものか)
    fn hits(&self, b: &Group) -> Vec<(usize, Ty)> {
        let mut hit = Vec::new();
        for (i, m) in b.marks.iter().enumerate() {
            let ty = match m.obj {
                Obj::Inode(o) if o == self.id => Ty::Inode,
                Obj::Inode(o) if Some(o) == self.parent && (m.mask & FAN_EVENT_ON_CHILD != 0 || ignore_flags(m) & FAN_EVENT_ON_CHILD != 0) => Ty::Parent,
                Obj::Mount(n) if Some(n) == self.mnt => Ty::Other,
                Obj::Sb(fs) if fs == self.id.0 => Ty::Other,
                _ => continue,
            };
            hit.push((i, ty));
        }
        hit
    }

    /// 当たった印のまとめと無視の印から、このグループに知らせるもの (fd で知らせるので ONDIR と EVENT_ON_CHILD は出さない。
    /// Linux の fanotify_group_event_mask)
    fn mask_for(&self, b: &Group, hit: &[(usize, Ty)], ev: u32) -> u32 {
        let child = self.parent.is_some();
        let event = ev | if self.is_dir { FAN_ONDIR } else { 0 } | if child { FAN_EVENT_ON_CHILD } else { 0 };
        let (mut marks, mut ignored) = (0, 0);
        for &(i, ty) in hit {
            let m = &b.marks[i];
            ignored |= effective_ignore(m, self.is_dir, ty == Ty::Parent);
            if applicable(m.mask, self.is_dir, ty == Ty::Parent) {
                marks |= m.mask;
            }
        }
        event & marks & !ignored & OUTGOING & !EVENT_FLAGS
    }
}

/// できごとを、印を置いたグループに届ける (Linux の fsnotify と send_to_group と fanotify_handle_event)。path は開いた
/// ときのパス (なければ inode のできごと: マウントと親の印は見ない)。deliver でなければ、書くと消える無視の印を消すだけ
/// (fd を渡せないできごと: O_TRUNC、ftruncate、truncate)
fn dispatch(path: Option<&str>, ino: &InodeRef, mask: u32, deliver: bool) {
    let ev = mask & ALL_EVENTS;
    if ev == 0 {
        return;
    }
    let meta = ino.meta();
    let path = path.map(|p| p.trim_start_matches('/'));
    let all = groups();
    let at = Place::of(path, ino, ev, &all);
    let pid = proc::current().tgid;
    let tid = proc::current().pid;
    let mut woke = Vec::new();
    for g in all {
        let mut b = g.borrow_mut();
        let hit = at.hits(&b);
        if hit.is_empty() {
            continue;
        }
        if ev & FAN_MODIFY != 0 {
            modified(&mut b, hit.iter().map(|&(i, _)| i));
        }
        if !deliver || b.flags & FID_BITS != 0 {
            continue;
        }
        // fd で知らせるのは、ふつうのファイルとディレクトリだけ
        if !at.is_dir && meta.mode & vfs::S_IFMT != vfs::S_IFREG {
            continue;
        }
        let out = at.mask_for(&b, &hit, ev);
        if out == 0 {
            continue;
        }
        let who = if b.flags & FAN_REPORT_TID != 0 { tid } else { pid };
        if push(&mut b, Event { mask: out, pid: who, obj: Some((ino.clone(), path.map_or_else(|| Spot::nowhere(String::new()), |p| Spot::new(p.into())))), mnt: at.mnt.unwrap_or(0), perm: None, fid: None }) {
            woke.push(g.clone());
        }
    }
    for g in woke {
        wake(&g);
    }
}

/// 許しを待つできごと (Linux の fsnotify の FS_*_PERM と fanotify_get_response): 印の当たるグループに、優先の高いもの
/// (PRE_CONTENT、CONTENT の順。同じものは作った順) から 1 つずつ聞き、答えが来るまで眠る (kill でだけ起きる: Linux の
/// TASK_KILLABLE。ほかのシグナルは戻ってから)。FAN_DENY ならそこで、答えの errno (なければ EPERM)。あふれて
/// ためられなかったときと、答える前にグループを閉じたときは許したことに
pub fn perm(path: &str, ino: &InodeRef, mask: u32, range: Option<(u64, u64)>) -> Result<(), i64> {
    let meta = ino.meta();
    // fd で知らせるので、ふつうのファイルとディレクトリだけ
    if !meta.is_dir() && meta.mode & vfs::S_IFMT != vfs::S_IFREG {
        return Ok(());
    }
    let ev = mask & PERM_EVENTS;
    let all = groups();
    let mut asks: Vec<GroupRef> = all.iter().filter(|g| g.borrow().class != 0).cloned().collect();
    if ev == 0 || asks.is_empty() {
        return Ok(());
    }
    asks.sort_by_key(|g| core::cmp::Reverse(g.borrow().class));
    let at = Place::of(Some(path), ino, ev, &all);
    drop(all);
    let pid = proc::current().tgid;
    let tid = proc::current().pid;
    for g in asks {
        let p = Perm::new(range);
        let (full, woke) = {
            let mut b = g.borrow_mut();
            let hit = at.hits(&b);
            if hit.is_empty() {
                continue;
            }
            let out = at.mask_for(&b, &hit, ev);
            if out == 0 {
                continue;
            }
            let full = b.queue.len() >= b.max_events;
            let who = if b.flags & FAN_REPORT_TID != 0 { tid } else { pid };
            let e = Event { mask: out, pid: who, obj: Some((ino.clone(), Spot::new(path.into()))), mnt: at.mnt.unwrap_or(0), perm: Some(p.clone()), fid: None };
            (full, push(&mut b, e))
        };
        if woke {
            wake(&g);
        }
        if full {
            continue;
        }
        // 待つあいだはグループを持たない (閉じたら Drop が FAN_ALLOW で答える)
        let weak = Rc::downgrade(&g);
        drop(g);
        while p.state.get() != P_ANSWERED {
            if let Err(e) = proc::sleep_killable(p.chan()) {
                cancel(&weak, &p);
                return Err(e);
            }
        }
        let r = p.response.get();
        if r & FAN_AUDIT != 0 {
            audit(&p);
        }
        if r & FAN_ALLOW == 0 {
            let errno = (r >> 24) as i64;
            return Err(if errno != 0 { -errno } else { -EPERM });
        }
    }
    Ok(())
}

/// 待っていたプロセスが kill された: まだ読まれていなければためたものから外し、読まれていれば答えを捨てる印を
fn cancel(g: &Weak<RefCell<Group>>, p: &Rc<Perm>) {
    match p.state.get() {
        P_QUEUED => {
            if let Some(g) = g.upgrade() {
                g.borrow_mut().queue.retain(|e| !e.perm.as_ref().is_some_and(|q| Rc::ptr_eq(q, p)));
            }
        }
        P_REPORTED => p.state.set(P_CANCELED),
        _ => {}
    }
}

/// FAN_AUDIT の答え: AUDIT_FANOTIFY の記録 (Linux の audit_fanotify: 答えは FAN_ALLOW か FAN_DENY、FAN_INFO の規則が
/// なければ種類 0 と trust 2 (わからない))
fn audit(p: &Perm) {
    const AUDIT_FANOTIFY: u16 = 1331;
    let resp = p.response.get() & (FAN_ALLOW | FAN_DENY);
    let (ty, rule, subj, obj) = p.rule.get();
    let body = if ty == 0 {
        alloc::format!("resp={} fan_type=0 fan_info=0 subj_trust=2 obj_trust=2", resp)
    } else {
        alloc::format!("resp={} fan_type={} fan_info={:X} subj_trust={} obj_trust={}", resp, ty, rule, subj, obj)
    };
    crate::audit::log_task(AUDIT_FANOTIFY, &body);
}

/// できごとを 1 つためる (Linux の fsnotify_insert_event と fanotify_merge)。あふれていれば FAN_Q_OVERFLOW を 1 つだけ。
/// まだ読まれていない同じもの (同じファイル、同じプロセス) があれば、それに足す (知らせない)。ためたら true
fn push(b: &mut Group, e: Event) -> bool {
    // 長いパスを持ちすぎるときも、いっぱいと同じ
    let heavy = e.mask & PERM_EVENTS == 0 && e.obj.as_ref().is_some_and(|(_, s)| crate::home::may_hold(s.text(), 0).is_err());
    if b.queue.len() >= b.max_events || heavy {
        if b.overflowed {
            return false;
        }
        b.overflowed = true;
        b.queue.push_back(Event { mask: FAN_Q_OVERFLOW, pid: 0, obj: None, mnt: 0, perm: None, fid: None });
    } else {
        if e.mask & PERM_EVENTS == 0
            && let Some(old) = b.queue.iter_mut().rev().find(|o| o.pid == e.pid && o.mask & (PERM_EVENTS | FAN_Q_OVERFLOW) == 0 && same(o, &e))
        {
            old.mask |= e.mask;
            return false;
        }
        b.queue.push_back(e);
    }
    b.generation += 1;
    true
}

/// まとめてよい同じもの (Linux の fanotify_should_merge): fd で知らせるものは同じファイル (開いたパス) とマウント、FID の
/// ものは同じ中身で、ディレクトリのものかどうかと FAN_RENAME かどうかも同じもの
fn same(o: &Event, e: &Event) -> bool {
    match (&o.obj, &e.obj, &o.fid, &e.fid) {
        (Some((i, p)), Some((j, q)), _, _) => o.mnt == e.mnt && i.id() == j.id() && p.text() == q.text(),
        (None, None, Some(a), Some(b)) => (o.mask ^ e.mask) & (FAN_ONDIR | FAN_RENAME) == 0 && a == b,
        _ => false,
    }
}

/// 書いた: 当たった印のうち、SURV_MODIFY のない無視の印は消える (Linux の send_to_group)
fn modified(b: &mut Group, hit: impl Iterator<Item = usize>) {
    for i in hit {
        let m = &mut b.marks[i];
        if m.flags & M_SURV == 0 && m.ignore != 0 {
            let before = calc_mask(m);
            m.ignore = 0;
            count(calc_mask(m), true);
            count(before, false);
        }
    }
}

fn wake(g: &GroupRef) {
    proc::wakeup(chan(g));
    proc::poll_wake(chan(g));
    crate::fasync::kill(chan(g), crate::signal::SIGIO, crate::fasync::POLL_IN);
}

/// FID のハンドル (Linux の fanotify_encode_fh と exportfs_encode_fid)。ファイルシステムのものがなければ、番号と
/// generation 0 の 8 バイト (name_to_handle_at の AT_HANDLE_FID と同じもの)
fn fh_of(i: &InodeRef) -> Fh {
    i.encode_fh(None).unwrap_or((1, [(i.id().1 as u32).to_le_bytes(), 0u32.to_le_bytes()].concat()))
}

/// ファイルシステムの f_fsid (statfs の 56 バイトめから: Linux の vfs_get_fsid)
fn fsid_of(i: &InodeRef) -> Result<u64, i64> {
    let b = vfs::statfs(i)?;
    Ok(u64::from_le_bytes(b[56..64].try_into().unwrap()))
}

/// FID のグループがあるか
fn fid_groups() -> bool {
    list().iter().any(|w| w.upgrade().is_some_and(|g| g.borrow().flags & FID_BITS != 0))
}

/// FID で知らせるできごとのもと (Linux の fsnotify の引数)
struct Src<'a> {
    /// FAN_* (ディレクトリのものなら FAN_ONDIR も)
    mask: u32,
    /// できごとの inode (作る・消す・名前を変えるでは、その項目のもの)
    ino: &'a InodeRef,
    /// 開いたときのパス (マウントの印のため。パスのないできごと (dentry と inode のもの) は None)
    path: Option<&'a str>,
    /// 項目のできごとならそのディレクトリと名前。ほかは入っているディレクトリと名前 (わかれば)
    dir: Option<(&'a InodeRef, &'a str)>,
    /// 項目のできごと (作る、消す、名前を変える)
    dirent: bool,
    /// FAN_RENAME の新しいディレクトリと名前
    new: Option<(&'a InodeRef, &'a str)>,
}

impl<'a> Src<'a> {
    /// inode そのもののできごと (親も名前もない: Linux の fsnotify_inode)
    fn inode(ino: &'a InodeRef, mask: u32) -> Src<'a> {
        Src { mask: mask | if ino.meta().is_dir() { FAN_ONDIR } else { 0 }, ino, path: None, dir: None, dirent: false, new: None }
    }
}

/// 当たった印の置きどころ (Linux の FSNOTIFY_ITER_TYPE_*)
const T_INODE: u32 = 1;
const T_MOUNT: u32 = 2;
const T_SB: u32 = 4;
const T_PARENT: u32 = 8;
const T_INODE2: u32 = 16;

/// FID のグループにできごとを届ける (Linux の fsnotify と fanotify_group_event_mask)。印は、項目のできごとならその
/// ディレクトリ (FAN_RENAME は新しいディレクトリも)、ほかはそのもの、子を見ている親 (FAN_EVENT_ON_CHILD)、マウント
/// (パスのあるもの)、ファイルシステム
fn fid_event(s: Src) {
    let ev = s.mask & ALL_EVENTS;
    if ev == 0 || !fid_groups() {
        return;
    }
    let all = groups();
    let ondir = s.mask & FAN_ONDIR != 0;
    let main = if s.dirent { s.dir.map(|(d, _)| d.id()) } else { Some(s.ino.id()) };
    let main2 = s.new.map(|(d, _)| d.id());
    let fs = s.ino.id().0;
    let mnt = s.path.map(|p| vfs::mount_of(p.trim_start_matches('/')).0);
    // その inode (マウント、ファイルシステム) に置いた印の待つもののまとめ (Linux の i_fsnotify_mask など)
    let objmask = |o: Obj| all.iter().fold(0, |a, g| g.borrow().marks.iter().filter(|m| m.obj == o).fold(a, |a, m| a | calc_mask(m)));
    // 子のこのできごとを待っている親 (Linux の __fsnotify_parent の parent_interested)
    let parent = if s.dirent { None } else { s.dir.map(|(d, _)| d.id()) };
    let interested = parent.is_some_and(|p| {
        let pm = objmask(Obj::Inode(p));
        pm & FAN_EVENT_ON_CHILD != 0 && pm & ev != 0
    });
    // 親と名前のいる印 (Linux の fsnotify_event_needs_parent: ディレクトリでないものの、FAN_EVENT_ON_CHILD のついた印)
    let needed = !s.dirent && !ondir && {
        let m = objmask(Obj::Inode(s.ino.id())) | objmask(Obj::Sb(fs)) | mnt.map_or(0, |n| objmask(Obj::Mount(n)));
        m & FAN_EVENT_ON_CHILD != 0 && m & ev != 0
    };
    let dir = if s.dirent || interested || needed { s.dir } else { None };
    let event = ev | (s.mask & FAN_ONDIR) | if interested { FAN_EVENT_ON_CHILD } else { 0 };
    let pid = proc::current().tgid;
    let tid = proc::current().pid;
    let mut woke = Vec::new();
    for g in all.iter().filter(|g| g.borrow().flags & FID_BITS != 0) {
        let mut b = g.borrow_mut();
        let mut hit: Vec<(usize, u32)> = Vec::new();
        for (i, m) in b.marks.iter().enumerate() {
            match m.obj {
                Obj::Inode(o) => {
                    if Some(o) == main {
                        hit.push((i, T_INODE));
                    }
                    if Some(o) == main2 {
                        hit.push((i, T_INODE2));
                    }
                    if interested && Some(o) == parent {
                        hit.push((i, T_PARENT));
                    }
                }
                Obj::Mount(n) if Some(n) == mnt => hit.push((i, T_MOUNT)),
                Obj::Sb(f) if f == fs => hit.push((i, T_SB)),
                _ => {}
            }
        }
        if hit.is_empty() {
            continue;
        }
        if ev & FAN_MODIFY != 0 {
            modified(&mut b, hit.iter().map(|&(i, _)| i));
        }
        let fid_mode = b.flags & FID_BITS;
        // 親の FID だけを知らせるグループには、知らせるディレクトリがいる
        if fid_mode & FAN_REPORT_FID == 0 && dir.is_none() && !ondir {
            continue;
        }
        let (mut marks, mut ignored, mut matched) = (0, 0, 0);
        for &(i, ty) in &hit {
            let m = &b.marks[i];
            ignored |= effective_ignore(m, ondir, ty == T_PARENT);
            if applicable(m.mask, ondir, ty == T_PARENT) {
                marks |= m.mask;
                matched |= ty;
            }
        }
        // FID では ONDIR も知らせる (EVENT_ON_CHILD は出さない)。できごとのない印だけのものは知らせない
        let test = event & marks & !ignored;
        if test & !EVENT_FLAGS == 0 {
            continue;
        }
        let out = test & OUTGOING;
        let fsid = b.marks[hit[0].0].fsid;
        let info = fid_info(fid_mode, out, &s, dir, matched);
        let who = if b.flags & FAN_REPORT_TID != 0 { tid } else { pid };
        if push(&mut b, Event { mask: out, pid: who, obj: None, mnt: 0, perm: None, fid: Some(Fid { fsid, info }) }) {
            woke.push(g.clone());
        }
    }
    for g in woke {
        wake(&g);
    }
}

/// FID のグループに知らせる中身 (Linux の fanotify_alloc_event)。out はこのグループに知らせるもの、dir は知らせる
/// ディレクトリと名前 (項目のできごとのディレクトリか、親)、matched は当たった印の置きどころ
fn fid_info(fid_mode: u32, out: u32, s: &Src, dir: Option<(&InodeRef, &str)>, matched: u32) -> Info {
    let dirent = out & DIRENT_EVENTS != 0;
    let ondir = out & FAN_ONDIR != 0;
    let dino = dir.map(|(d, _)| d);
    // 知らせるもの (fanotify_fid_inode: 項目のできごとはディレクトリ、TARGET_FID ならその項目) と、知らせるディレクトリ
    // (fanotify_dfid_inode: 項目のできごとはそのディレクトリ、ディレクトリのできごとはそれ自身、ほかは親)
    let mut id = if dirent && fid_mode & FAN_REPORT_TARGET_FID == 0 { dino.unwrap_or(s.ino) } else { s.ino };
    let mut dirid = if dirent {
        dino
    } else if s.ino.meta().is_dir() {
        Some(s.ino)
    } else {
        dino
    };
    let mut name = dir.map(|(_, n)| n);
    let (mut child, mut name_event, mut moved) = (None, false, None);
    if fid_mode & FAN_REPORT_DIR_FID != 0
        && let Some(d) = dirid
    {
        // 子の FID も (項目のできごとは TARGET_FID で、ほかは FID で、ディレクトリでないもの)
        let report_child = if dirent { fid_mode & FAN_REPORT_TARGET_FID != 0 } else { fid_mode & FAN_REPORT_FID != 0 && !ondir };
        if report_child && id.id() != d.id() {
            child = Some(id);
        }
        id = d;
        if fid_mode & FAN_REPORT_NAME == 0 {
            name_event = child.is_some();
            name = None;
        } else if dirent || !ondir {
            name_event = true;
        }
        // FAN_RENAME: 元のディレクトリと名前は元のディレクトリかファイルシステムの印に当たったとき、新しいものは新しい
        // ディレクトリかファイルシステムの印に当たったとき
        if out & FAN_RENAME != 0 {
            if matched & (T_SB | T_INODE) == 0 {
                dirid = None;
                name = None;
            }
            if matched & (T_SB | T_INODE2) != 0 {
                moved = s.new;
            }
        }
    }
    if name_event && (name.is_some() || moved.is_some() || child.is_some()) {
        Info::Name { dir: dirid.map(fh_of), name: name.unwrap_or("").into(), dir2: moved.map(|(d, n)| (fh_of(d), n.into())), child: child.map(fh_of) }
    } else {
        Info::Fid(fh_of(id))
    }
}

/// FID の情報を、知らせる順に (種類, ハンドル, 名前) で (Linux の copy_info_records_to_user: ディレクトリと名前、新しい
/// ディレクトリと名前、それからもの)
fn fid_recs(fid_mode: u32, mask: u32, info: &Info) -> Vec<(u8, &Fh, &str)> {
    let mut v = Vec::new();
    let mut ty = 0;
    let obj = match info {
        Info::Fid(fh) => Some(fh),
        Info::Name { dir, name, dir2, child } => {
            if let Some(d) = dir {
                ty = if mask & FAN_RENAME != 0 {
                    INFO_OLD_DFID_NAME
                } else if name.is_empty() {
                    INFO_DFID
                } else {
                    INFO_DFID_NAME
                };
                v.push((ty, d, name.as_str()));
            }
            if let Some((d, n)) = dir2 {
                ty = INFO_NEW_DFID_NAME;
                v.push((ty, d, n.as_str()));
            }
            child.as_ref()
        }
    };
    if let Some(fh) = obj {
        // FID だけのグループと 2 つめは FID。名前を知らせるグループの、名前のないディレクトリのものは "." の DFID_NAME。
        // 項目のできごととディレクトリのものは DFID
        let rec = if fid_mode == FAN_REPORT_FID || ty != 0 {
            (INFO_FID, fh, "")
        } else if fid_mode & FAN_REPORT_NAME != 0 && mask & FAN_ONDIR != 0 {
            (INFO_DFID_NAME, fh, ".")
        } else if mask & (DIRENT_EVENTS | FAN_ONDIR) != 0 {
            (INFO_DFID, fh, "")
        } else {
            (INFO_FID, fh, "")
        };
        v.push(rec);
    }
    v
}

/// FID の情報 1 つの長さ (Linux の fanotify_fid_info_len: 見出しとハンドル、名前があれば名前と NUL。4 バイトにそろえる)
fn fid_rec_len(fh: &Fh, name: &str) -> usize {
    (FID_HDR_LEN + fh.1.len() + if name.is_empty() { 0 } else { name.len() + 1 } + 3) & !3
}

/// できごと 1 つを読むときの長さ (Linux の fanotify_event_len)
fn event_len(gflags: u32, e: &Event) -> usize {
    let fid = e.fid.as_ref().map_or(0, |f| fid_recs(gflags & FID_BITS, e.mask, &f.info).iter().map(|(_, fh, n)| fid_rec_len(fh, n)).sum());
    let range = if e.perm.as_ref().is_some_and(|p| p.range.is_some()) { RANGE_INFO_LEN } else { 0 };
    META_LEN + fid + if gflags & FAN_REPORT_PIDFD != 0 { PIDFD_INFO_LEN } else { 0 } + range + if e.mask & MOUNT_EVENTS != 0 { MNT_INFO_LEN } else { 0 }
}

/// 開いたファイルのパスのできごとを FID のグループへ: 入っているディレクトリと名前をつける。mount ならマウントの印も
fn fid_path(path: &str, ino: &InodeRef, mask: u32, mount: bool) {
    if !fid_groups() {
        return;
    }
    let p = path.trim_start_matches('/');
    let parent = vfs::notify::parent(p);
    let mut s = Src::inode(ino, mask);
    s.path = if mount { Some(p) } else { None };
    s.dir = parent.as_ref().map(|(d, n)| (d, n.as_str()));
    fid_event(s);
}

/// 開いたファイルに起きたこと (開く、読む、書く、閉じる: vfs::notify)
pub fn file_event(path: &str, ino: &InodeRef, mask: u32) {
    if MARKS.load(Relaxed) != 0 {
        dispatch(Some(path), ino, mask, true);
        fid_path(path, ino, mask, true);
    }
}

/// 開いた口を通さずに中身が変わった (O_TRUNC、ftruncate): fd では知らせない (Linux もパスのないできごと。FID には
/// 入っているディレクトリと名前つきで)。書くと消える無視の印は消える
pub fn change_event(path: &str, ino: &InodeRef, mask: u32) {
    if MARKS.load(Relaxed) != 0 && mask & FAN_MODIFY != 0 {
        dispatch(Some(path), ino, mask, false);
        fid_path(path, ino, mask, false);
    }
}

/// inode そのものに起きたこと (リンクの数の ATTRIB、MOVE_SELF など: Linux の fsnotify_inode): fd では知らせない
pub fn self_event(ino: &InodeRef, mask: u32) {
    if MARKS.load(Relaxed) != 0 {
        if mask & FAN_MODIFY != 0 {
            dispatch(None, ino, mask, false);
        }
        fid_event(Src::inode(ino, mask));
    }
}

/// 名前のあるものの属性や中身が変わった (Linux の fsnotify_change): parent は入っているディレクトリと名前
pub fn dentry_event(parent: Option<(&InodeRef, &str)>, ino: &InodeRef, mask: u32) {
    if MARKS.load(Relaxed) != 0 {
        if mask & FAN_MODIFY != 0 {
            dispatch(None, ino, mask, false);
        }
        let mut s = Src::inode(ino, mask);
        s.dir = parent;
        fid_event(s);
    }
}

/// ディレクトリ dir の name に child ができた・なくなった (FAN_CREATE、FAN_DELETE)
pub fn entry_event(dir: &InodeRef, name: &str, child: &InodeRef, mask: u32) {
    if MARKS.load(Relaxed) != 0 {
        fid_event(Src { mask, ino: child, path: None, dir: Some((dir, name)), dirent: true, new: None });
    }
}

/// 名前を変えた (Linux の fsnotify_move の順): FAN_RENAME (元と新しいディレクトリと名前)、MOVED_FROM、MOVED_TO、上書き
/// したもののリンクの数の ATTRIB、動かしたものの MOVE_SELF
pub fn rename_event(od: &InodeRef, on: &str, nd: &InodeRef, nn: &str, moved: &InodeRef, target: Option<&InodeRef>) {
    if MARKS.load(Relaxed) == 0 {
        return;
    }
    let d = if moved.meta().is_dir() { FAN_ONDIR } else { 0 };
    fid_event(Src { mask: FAN_RENAME | d, ino: moved, path: None, dir: Some((od, on)), dirent: true, new: Some((nd, nn)) });
    fid_event(Src { mask: FAN_MOVED_FROM | d, ino: moved, path: None, dir: Some((od, on)), dirent: true, new: None });
    fid_event(Src { mask: FAN_MOVED_TO | d, ino: moved, path: None, dir: Some((nd, nn)), dirent: true, new: None });
    if let Some(t) = target {
        fid_event(Src::inode(t, FAN_ATTRIB));
    }
    fid_event(Src::inode(moved, FAN_MOVE_SELF));
}

/// inode がなくなった: DELETE_SELF を知らせて、その印を外す (Linux の fsnotify_inoderemove)
pub fn gone(ino: &InodeRef) {
    if MARKS.load(Relaxed) == 0 {
        return;
    }
    fid_event(Src::inode(ino, FAN_DELETE_SELF));
    let id = ino.id();
    for g in groups() {
        let class = g.borrow().class;
        g.borrow_mut().marks.retain(|m| {
            let keep = m.obj != Obj::Inode(id);
            if !keep {
                count(calc_mask(m), false);
                mark_count(class, false);
            }
            keep
        });
    }
}

/// 知らせの fd を読む人の表に開く (Linux の create_fd: fd をとってから、その印なしに開く)。Err は負の errno
fn create_fd(g: &Group, ino: &InodeRef, at: &Spot) -> Result<i32, i64> {
    let acc = g.f_flags & O_ACCMODE;
    let reg = ino.meta().mode & vfs::S_IFMT == vfs::S_IFREG;
    if acc != file::O_RDONLY && reg {
        if proc::executing(ino.id()) {
            return Err(-26); // ETXTBSY
        }
        vfs::check_writable(&at.here())?;
    }
    let f = file::new(Kind::Inode(ino.clone(), at.clone()), g.f_flags & !(O_CLOEXEC | O_LARGEFILE));
    f.borrow_mut().nonotify = true;
    let fd = proc::current().files().add(f, g.f_flags & O_CLOEXEC != 0, 0)?;
    Ok(fd as i32)
}

/// aios がえらんだちがい (fanotify-fd-perm): 読む人がそのファイルを event_f_flags の口で開けなければ (DAC: 持ち主・組・
/// ほかの許可と capability)、fd を渡さない (FAN_NOFD。FAN_REPORT_FD_ERROR なら -EACCES)。Linux は読む人の許可を見ずに
/// 開いて渡すので、CAP_SYS_ADMIN を持ったまま uid を変えたプログラムに、読めないファイルの fd が渡る (fanotify(7) の BUGS)
fn reader_may_open(g: &Group, ino: &InodeRef) -> Result<(), i64> {
    let want = match g.f_flags & O_ACCMODE {
        file::O_RDONLY => crate::cred::R,
        file::O_WRONLY => crate::cred::W,
        _ => crate::cred::R | crate::cred::W,
    };
    crate::cred::current().check(&ino.meta(), want)
}

/// read: できごとを 24 バイトずつ (struct fanotify_event_metadata) と、そのファイルの fd。1 つめが入らなければ EINVAL
pub fn read(g: &GroupRef, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
    let me = proc::current().tgid;
    let mut off = 0;
    loop {
        let e = {
            let mut b = g.borrow_mut();
            let len = b.queue.front().map_or(0, |e| event_len(b.flags, e));
            match b.queue.front() {
                Some(_) if dst.len() - off < len => {
                    if off > 0 {
                        return Ok(off);
                    }
                    return Err(crate::why::inval());
                }
                Some(_) => {
                    let e = b.queue.pop_front().unwrap();
                    if e.mask & FAN_Q_OVERFLOW != 0 {
                        b.overflowed = false;
                    }
                    if let Some(p) = &e.perm {
                        p.state.set(P_REPORTED);
                    }
                    Some(e)
                }
                None => None,
            }
        };
        let Some(e) = e else {
            if off > 0 {
                return Ok(off);
            }
            if nonblock {
                return Err(-EAGAIN);
            }
            proc::sleep(chan(g))?;
            continue;
        };
        let (unpriv, fd_error) = {
            let b = g.borrow();
            (b.unpriv, b.flags & FAN_REPORT_FD_ERROR != 0)
        };
        let mut fd = FAN_NOFD;
        if let Some((ino, path)) = &e.obj
            && !unpriv
        {
            // 借りは match の前で返す (腕でできごとを戻すので)
            let may = reader_may_open(&g.borrow(), ino);
            let refused = may.is_err();
            let made = match may {
                Ok(()) => create_fd(&g.borrow(), ino, path),
                Err(err) => Err(err),
            };
            fd = match made {
                Ok(fd) => fd,
                Err(err) if fd_error => err as i32,
                // 開けない人には fd なしで (fanotify-fd-perm)。許しを待つものは答える fd がいるので、開けなかったものとして下へ
                Err(_) if refused && e.perm.is_none() => FAN_NOFD,
                // aios がえらんだちがい (fanotify-read-error): 2 つめから先のできごとの fd を開けなければ、そのできごとは
                // ためたまま (先頭に戻す) で、写せた分の長さを返す。次の read はそのできごとから: またしくじれば、その
                // エラーを返す (できごとは捨てる: 1 つめのときは Linux と同じ。許しを待つものは FAN_DENY で答える)。Linux
                // は写せた分を返し、しくじったできごとはなくなって、エラーも分からない (fanotify(7) の BUGS)
                Err(err) => {
                    if off > 0 {
                        if let Some(p) = &e.perm {
                            p.state.set(P_QUEUED);
                        }
                        g.borrow_mut().queue.push_front(e);
                        return Ok(off);
                    }
                    if let Some(p) = &e.perm {
                        p.answer(FAN_DENY);
                    }
                    return Err(err);
                }
            };
        }
        // 許しを待つものは、答えを待つ並びへ (答えの write は fd で探す。FAN_REPORT_FD_ERROR のエラーの fd では答えられない:
        // Linux も、グループを閉じるまで待つ)
        if let Some(p) = &e.perm {
            p.fd.set(fd);
            g.borrow_mut().access.push(p.clone());
        }
        // 権限のないグループには、ほかのプロセスの pid は見せない。pid は読む人から見た番号 (PID の namespace)
        let pid = if unpriv && e.pid != me { 0 } else { crate::ns::local_or_0(e.pid) };
        let (gflags, len) = {
            let b = g.borrow();
            (b.flags, event_len(b.flags, &e))
        };
        let mut m = [0u8; META_LEN];
        m[0..4].copy_from_slice(&(len as u32).to_le_bytes());
        m[4] = 3; // FANOTIFY_METADATA_VERSION
        m[6..8].copy_from_slice(&(META_LEN as u16).to_le_bytes());
        m[8..16].copy_from_slice(&(e.mask as u64).to_le_bytes());
        m[16..20].copy_from_slice(&fd.to_le_bytes());
        m[20..24].copy_from_slice(&(pid as i32).to_le_bytes());
        dst[off..off + META_LEN].copy_from_slice(&m);
        // FID の情報 (struct fanotify_event_info_fid: 見出し、fsid、struct file_handle、名前と NUL、0 でそろえる)
        let mut at = off + META_LEN;
        if let Some(f) = &e.fid {
            for (ty, fh, name) in fid_recs(gflags & FID_BITS, e.mask, &f.info) {
                let n = fid_rec_len(fh, name);
                let r = &mut dst[at..at + n];
                r.fill(0);
                r[0] = ty;
                r[2..4].copy_from_slice(&(n as u16).to_le_bytes());
                r[4..12].copy_from_slice(&f.fsid.to_le_bytes());
                r[12..16].copy_from_slice(&(fh.1.len() as u32).to_le_bytes());
                r[16..20].copy_from_slice(&fh.0.to_le_bytes());
                r[FID_HDR_LEN..FID_HDR_LEN + fh.1.len()].copy_from_slice(&fh.1);
                r[FID_HDR_LEN + fh.1.len()..FID_HDR_LEN + fh.1.len() + name.len()].copy_from_slice(name.as_bytes());
                at += n;
            }
        }
        if gflags & FAN_REPORT_PIDFD != 0 {
            // できごとを起こしたプロセスの pidfd (FAN_REPORT_TID ならそのスレッドの: PIDFD_THREAD)。もう片づけられたものも
            // (Linux 7.4 も: PIDFD_STALE)。pid を見せないもの (FAN_Q_OVERFLOW、ほかの人のもの) は FAN_NOPIDFD
            // (FAN_REPORT_FD_ERROR なら -ESRCH)
            let thread = gflags & FAN_REPORT_TID != 0;
            let pidfd = if pid != 0 { crate::syscall::pidfd_install(e.pid, thread, false).map_err(|e| e as i32) } else { Err(-ESRCH as i32) };
            let pidfd = match pidfd {
                Ok(fd) => fd,
                Err(err) if fd_error => err,
                Err(err) if err == -ESRCH as i32 => FAN_NOPIDFD,
                Err(_) => FAN_EPIDFD,
            };
            let mut r = [0u8; PIDFD_INFO_LEN];
            r[0] = FAN_EVENT_INFO_TYPE_PIDFD;
            r[2..4].copy_from_slice(&(PIDFD_INFO_LEN as u16).to_le_bytes());
            r[4..8].copy_from_slice(&pidfd.to_le_bytes());
            dst[at..at + PIDFD_INFO_LEN].copy_from_slice(&r);
            at += PIDFD_INFO_LEN;
        }
        // 中身の前の許しは、ファイルのどこか (Linux の copy_range_info_to_user: pidfd のあと)
        if let Some((o, n)) = e.perm.as_ref().and_then(|p| p.range) {
            let mut r = [0u8; RANGE_INFO_LEN];
            r[0] = FAN_EVENT_INFO_TYPE_RANGE;
            r[2..4].copy_from_slice(&(RANGE_INFO_LEN as u16).to_le_bytes());
            r[8..16].copy_from_slice(&o.to_le_bytes());
            r[16..24].copy_from_slice(&n.to_le_bytes());
            dst[at..at + RANGE_INFO_LEN].copy_from_slice(&r);
            at += RANGE_INFO_LEN;
        }
        // マウントのできごとは、そのマウントの番号 (Linux の copy_mnt_info_to_user: pidfd のあと)
        if e.mask & MOUNT_EVENTS != 0 {
            let mut r = [0u8; MNT_INFO_LEN];
            r[0] = FAN_EVENT_INFO_TYPE_MNT;
            r[2..4].copy_from_slice(&(MNT_INFO_LEN as u16).to_le_bytes());
            r[8..16].copy_from_slice(&e.mnt.to_le_bytes());
            dst[at..at + MNT_INFO_LEN].copy_from_slice(&r);
        }
        off += len;
    }
}

/// write: 許しの答え (struct fanotify_response: fd と response。Linux の process_access_response)。読んだ許しを待つ
/// できごとを fd で探して答え、待っているプロセスを起こす。なければ ENOENT。FAN_INFO なら、うしろに
/// struct fanotify_response_info_audit_rule (FAN_AUDIT の記録に書く規則)
pub fn write(g: &GroupRef, src: &[u8]) -> Result<usize, i64> {
    if src.len() < 8 {
        return Err(crate::why::inval());
    }
    let fd = i32::from_le_bytes(src[0..4].try_into().unwrap());
    let response = u32::from_le_bytes(src[4..8].try_into().unwrap());
    let errno = response >> 24;
    let class = g.borrow().class;
    if response & !(FAN_ALLOW | FAN_DENY | FAN_AUDIT | FAN_INFO | 0xff00_0000) != 0 {
        return Err(crate::why::inval());
    }
    match response & (FAN_ALLOW | FAN_DENY) {
        FAN_ALLOW if errno != 0 => return Err(crate::why::inval()),
        FAN_ALLOW => {}
        FAN_DENY => {
            if errno != 0 && class != FAN_CLASS_PRE_CONTENT {
                return Err(crate::why::inval());
            }
            // open・read・write で返してよいもの: EIO、EPERM、EBUSY、ETXTBSY、EAGAIN、ENOSPC、EDQUOT
            if !matches!(errno, 0 | 5 | 1 | 16 | 26 | 11 | 28 | 122) {
                return Err(crate::why::inval());
            }
        }
        _ => return Err(crate::why::inval()),
    }
    if response & FAN_AUDIT != 0 && g.borrow().flags & FAN_ENABLE_AUDIT == 0 {
        return Err(crate::why::inval());
    }
    let mut ret = 0;
    let mut rule = (0, 0, 0, 0);
    if response & FAN_INFO != 0 {
        // struct fanotify_response_info_audit_rule (ちょうど 16 バイト: 種類 1、pad 0、大きさ 16、規則の番号、subj_trust、
        // obj_trust)
        let info = &src[8..];
        if info.len() != 16 {
            return Err(crate::why::inval());
        }
        if info[0] != 1 || info[1] != 0 || u16::from_le_bytes([info[2], info[3]]) != 16 {
            return Err(crate::why::inval());
        }
        let w = |i: usize| u32::from_le_bytes(info[i..i + 4].try_into().unwrap());
        rule = (1, w(4), w(8), w(12));
        ret = info.len();
        if fd == FAN_NOFD {
            return Ok(8 + ret);
        }
    }
    if fd < 0 {
        return Err(crate::why::inval());
    }
    let p = {
        let mut b = g.borrow_mut();
        let i = b.access.iter().position(|p| p.fd.get() == fd).ok_or(-ENOENT)?;
        b.access.remove(i)
    };
    p.rule.set(rule);
    p.answer(response & !FAN_INFO);
    Ok(8 + ret)
}

/// /proc/PID/fdinfo の行 (Linux の fanotify_show_fdinfo): グループの flags と event-flags、それから印ごと (新しいものが先)
pub fn fdinfo(g: &GroupRef) -> String {
    let b = g.borrow();
    let mut s = alloc::format!("fanotify flags:{:x} event-flags:{:x}\n", b.flags & INIT_FLAGS, b.f_flags);
    for m in &b.marks {
        let mf = user_flags(m);
        match m.obj {
            Obj::Inode(_) => {
                s.push_str(&alloc::format!("fanotify ino:{:x} sdev:{:x} mflags:{:x} mask:{:x} ignored_mask:{:x} ", m.stat.0, m.stat.1, mf, m.mask, m.ignore));
                // ファイルの handle (Linux の show_mark_fhandle: exportfs_encode_fid。ファイルシステムのものがなければ、番号と
                // generation 0 の 8 バイト)
                if let Some(i) = &m.ino {
                    let (ty, fh) = fh_of(i);
                    s.push_str(&alloc::format!("fhandle-bytes:{:x} fhandle-type:{:x} f_handle:", fh.len(), ty));
                    for c in fh {
                        s.push_str(&alloc::format!("{:02x}", c));
                    }
                }
                s.push('\n');
            }
            Obj::Mount(id) => s.push_str(&alloc::format!("fanotify mnt_id:{:x} mflags:{:x} mask:{:x} ignored_mask:{:x}\n", id, mf, m.mask, m.ignore)),
            Obj::Sb(fs) => {
                let (ma, mi) = vfs::fs_dev(fs);
                s.push_str(&alloc::format!("fanotify sdev:{:x} mflags:{:x} mask:{:x} ignored_mask:{:x}\n", ma << 20 | mi, mf, m.mask, m.ignore));
            }
            Obj::MntNs(ns) => s.push_str(&alloc::format!("fanotify mnt_ns:{} mflags:{:x} mask:{:x} ignored_mask:{:x}\n", ns, mf, m.mask, m.ignore)),
        }
    }
    s
}

/// システムコール (main.rs が syscall::register で置く)
pub const SYSCALLS: &[u64] = {
    use crate::syscall::nr::*;
    &[FANOTIFY_INIT, FANOTIFY_MARK]
};

pub fn sys(n: u64, a: &[u64; 6]) -> Result<i64, i64> {
    use crate::syscall::nr::*;
    match n {
        FANOTIFY_INIT => init(a[0] as u32, a[1] as u32),
        FANOTIFY_MARK => mark(a[0] as i32, a[1] as u32, a[2], a[3] as i32, a[4] as usize),
        _ => Err(-38),
    }
}

/// マウントの namespace ns (inode の番号) で、マウント id (unique_mnt_id の番号) がついた・外れた (vfs::notify::mnt: Linux の
/// fsnotify_mnt)。その namespace に印を置いたグループへ、fd なしで (できごとを起こしたプロセスの pid。まとめない)
fn mnt_event(ns: u64, id: u64, mask: u32) {
    if MARKS.load(Relaxed) == 0 {
        return;
    }
    let (pid, tid) = (proc::current().tgid, proc::current().pid);
    let mut woke = Vec::new();
    for g in groups() {
        let mut b = g.borrow_mut();
        let Some(m) = b.marks.iter().find(|m| m.obj == Obj::MntNs(ns)) else { continue };
        let out = mask & m.mask & !m.ignore;
        if out == 0 {
            continue;
        }
        let who = if b.flags & FAN_REPORT_TID != 0 { tid } else { pid };
        if push(&mut b, Event { mask: out, pid: who, obj: None, mnt: id, perm: None, fid: None }) {
            woke.push(g.clone());
        }
    }
    for g in woke {
        wake(&g);
    }
}

/// path (開くパス) の ino を開いた口が、中身の前の許しを聞くか (Linux の file_set_fsnotify_mode_from_watchers: その
/// inode、マウント、ファイルシステム、子を見ている親に FAN_PRE_ACCESS を待つ印がある)。ふつうのファイルだけ
fn pre_watched(path: &str, ino: &InodeRef) -> bool {
    if ino.meta().mode & vfs::S_IFMT != vfs::S_IFREG {
        return false;
    }
    let all = groups();
    if !all.iter().any(|g| g.borrow().class == FAN_CLASS_PRE_CONTENT) {
        return false;
    }
    let at = Place::of(Some(path.trim_start_matches('/')), ino, FAN_PRE_ACCESS, &all);
    all.iter().filter(|g| g.borrow().class == FAN_CLASS_PRE_CONTENT).any(|g| {
        let b = g.borrow();
        let hit = at.hits(&b);
        !hit.is_empty() && at.mask_for(&b, &hit, FAN_PRE_ACCESS) != 0
    })
}

/// FIONREAD: ためたできごとを読むときの長さの和 (FID と pidfd の情報も)
fn queued_bytes(g: &GroupRef) -> usize {
    let b = g.borrow();
    b.queue.iter().map(|e| event_len(b.flags, e)).sum()
}

/// fanotify の fd の中身 (file::Kind::Ops。Linux の fanotify_fops)
pub struct FanotifyFile(pub GroupRef);

impl file::FileOps for FanotifyFile {
    fn describe(&self) -> String {
        "anon_inode:[fanotify]".into()
    }
    fn fasync_key(&self) -> Option<usize> {
        Some(chan(&self.0))
    }
    fn stream(&self) -> bool {
        true
    }
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        read(&self.0, dst, nonblock)
    }
    fn write(&self, src: &[u8], _nonblock: bool) -> Result<usize, i64> {
        write(&self.0, src)
    }
    /// read と write だけ (Linux の fanotify_fops: readv / writev は入れ物ごと、flags は RWF_HIPRI のほかは EOPNOTSUPP)
    fn rw_iter(&self, _write: bool) -> Option<bool> {
        Some(false)
    }
    fn fdinfo(&self) -> Result<String, i64> {
        Ok(fdinfo(&self.0))
    }
    fn event_gen(&self) -> u64 {
        self.0.borrow().generation
    }
    fn pending(&self) -> Option<u64> {
        Some(queued_bytes(&self.0) as u64)
    }
    fn fionread(&self) -> Option<Result<usize, i64>> {
        Some(Ok(queued_bytes(&self.0)))
    }
    fn readiness(&self) -> (bool, bool, bool) {
        (!self.0.borrow().queue.is_empty(), false, false)
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        Some(alloc::vec![chan(&self.0)])
    }
    fn noop_seek(&self) -> bool {
        true
    }
}

/// core の入り口 (vfs::notify) につなぐもの (main.rs)
pub struct Ops;

pub static OPS: Ops = Ops;

impl crate::vfs::notify::Notify for Ops {
    fn active(&self) -> bool {
        MARKS.load(Relaxed) != 0
    }
    fn self_event(&self, ino: &InodeRef, mask: u32) {
        self_event(ino, mask);
    }
    fn entry_event(&self, dir: &InodeRef, name: &str, child: &InodeRef, mask: u32) {
        entry_event(dir, name, child, mask);
    }
    fn dentry_event(&self, parent: Option<(&InodeRef, &str)>, ino: &InodeRef, mask: u32) {
        dentry_event(parent, ino, mask);
    }
    fn rename_event(&self, od: &InodeRef, on: &str, nd: &InodeRef, nn: &str, moved: &InodeRef, target: Option<&InodeRef>) {
        rename_event(od, on, nd, nn, moved, target);
    }
    fn file_event(&self, path: &str, ino: &InodeRef, mask: u32) {
        file_event(path, ino, mask);
    }
    fn change_event(&self, path: &str, ino: &InodeRef, mask: u32) {
        change_event(path, ino, mask);
    }
    fn gone(&self, ino: &InodeRef) {
        gone(ino);
    }
    fn modify_watched(&self) -> bool {
        MODIFY.load(Relaxed) != 0
    }
    fn perm(&self, path: &str, ino: &InodeRef, mask: u32, range: Option<(u64, u64)>) -> Result<(), i64> {
        perm(path, ino, mask, range)
    }
    fn pre_watched(&self, path: &str, ino: &InodeRef) -> bool {
        pre_watched(path, ino)
    }
    fn mnt_event(&self, ns: u64, id: u64, mask: u32) {
        mnt_event(ns, id, mask);
    }
}
