// ファイルまわりのシステムコール
use crate::file::{self, FileRef, Kind, Pipe, Stat, EBADF, EINVAL};
use crate::cred::{self, Cred, R as PR, W as PW, X as PX};
use crate::cuts::Cutting;
use crate::fs;
use crate::home::Spot;
// ファイルの出来事の知らせ (Linux の fsnotify: inotify は vfs::notify の向こう)
use crate::vfs::notify as inotify;
use crate::proc;
use crate::security::PathOp;
use crate::vfs::{self, InodeRef, NewNode, S_IFMT};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

const ENOENT: i64 = 2;
const ENXIO: i64 = 6;
const EACCES: i64 = 13;
const EFAULT: i64 = 14;
const EBUSY: i64 = 16;
const EEXIST: i64 = 17;
const ENOTDIR: i64 = 20;
pub const EISDIR: i64 = 21;
const ENOTTY: i64 = 25;
const ERANGE: i64 = 34;
const ENOTEMPTY: i64 = 39;

pub const AT_FDCWD: i64 = -100;
pub const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;
pub const AT_SYMLINK_FOLLOW: u64 = 0x400;
pub const AT_EMPTY_PATH: u64 = 0x1000;

pub const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_TRUNC: u64 = 0o1000;
const ETXTBSY: i64 = 26;
// arm64 の値 (x86 とは違う)
const O_DIRECTORY: u64 = crate::arch::abi::O_DIRECTORY as u64;
const O_NOFOLLOW: u64 = crate::arch::abi::O_NOFOLLOW as u64;
const O_CLOEXEC: u64 = 0o2000000;

const F_DUPFD: u64 = 0;
const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const F_SETOWN: u64 = 8;
const F_GETOWN: u64 = 9;
const F_SETSIG: u64 = 10;
const F_GETSIG: u64 = 11;
const F_SETOWN_EX: u64 = 15;
const F_GETOWN_EX: u64 = 16;
const F_GETOWNER_UIDS: u64 = 17;
const F_SETLEASE: u64 = 1024;
const F_GETLEASE: u64 = 1025;
const F_NOTIFY: u64 = 1026;
const F_DUPFD_QUERY: u64 = 1027;
const F_CREATED_QUERY: u64 = 1028;
const F_DUPFD_CLOEXEC: u64 = 1030;
const F_SETPIPE_SZ: u64 = 1031;
const F_GETPIPE_SZ: u64 = 1032;
const F_ADD_SEALS: u64 = 1033;
const F_GET_SEALS: u64 = 1034;
const F_GET_RW_HINT: u64 = 1035;
const F_SET_RW_HINT: u64 = 1036;
const F_GETDELEG: u64 = 1039;
const F_SETDELEG: u64 = 1040;
const FD_CLOEXEC: u64 = 1;

const O_NONBLOCK: u32 = 0o4000;
const FIONBIO: u64 = 0x5421;

/// いまのプロセスの umask (作るファイルの mode から外すもの)
pub fn umask() -> u32 {
    proc::current().files().umask
}

type R = Result<i64, i64>;

/// ユーザーの文字 (パス)。終わりの 0 もふくめて 4096 バイトをこえれば ENAMETOOLONG (Linux の getname)
pub fn user_str(va: usize) -> Result<String, i64> {
    const PATH_MAX: usize = 4096;
    let pt = proc::current().pt();
    let b = match pt.copy_in_str(va, PATH_MAX - 1) {
        Some(b) => b,
        None => return Err(if pt.copy_in(&mut vec![0u8; PATH_MAX], va).is_some() { -vfs::ENAMETOOLONG } else { -EFAULT }),
    };
    String::from_utf8(b).map_err(|_| -ENOENT)
}

pub use crate::proc::put_user as out;

pub fn file_of(fd: u64) -> Result<FileRef, i64> {
    proc::current().files().get(fd).cloned().ok_or_else(|| crate::why::bad_fd(fd))
}

fn inode_of(fd: u64) -> Result<InodeRef, i64> {
    inode_in(&file_of(fd)?)
}

fn inode_in(f: &FileRef) -> Result<InodeRef, i64> {
    f.borrow().node().map(|(i, _)| i.clone()).ok_or_else(crate::why::inval)
}

/// dirfd と path から、探索の基準にするディレクトリ (先頭 / なし)
/// dirfd が開いているディレクトリ (inode とパス)。AT_FDCWD か絶対パスなら None
pub fn base_ino(dirfd: i64, path: &str) -> Result<Option<(InodeRef, String)>, i64> {
    if path.starts_with('/') || dirfd == AT_FDCWD {
        return Ok(None);
    }
    let f = file_of(dirfd as u64)?;
    file::refresh(&f);
    let f = f.borrow();
    match &f.kind {
        Kind::Inode(i, p) if i.meta().is_dir() => Ok(Some((i.clone(), p.here().into_owned()))),
        _ => Err(-ENOTDIR),
    }
}

/// dirfd + path (ユーザーから写したもの) の inode。path が空で AT_EMPTY_PATH なら dirfd 自身
fn at_path(dirfd: i64, path: &str, flags: u64) -> Result<InodeRef, i64> {
    if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return Err(-ENOENT);
        }
        // AT_FDCWD なら、いまのディレクトリ
        if dirfd == AT_FDCWD {
            return vfs::cwd_inode(&proc::current().files().cwd());
        }
        return inode_of(dirfd as u64);
    }
    let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
    // 開いているディレクトリからで、パスの覚えにあるもの: 開いたファイルを借りたまま引く (ディレクトリのパスを写さない。
    // 覚えになければ、たどるのは借りを返してから)。まちがい (EBADF、ENOTDIR) の順は base_ino と同じ
    if !path.starts_with('/') && dirfd != AT_FDCWD {
        let f = file_of(dirfd as u64)?;
        file::refresh(&f);
        let hit = match &f.borrow().kind {
            Kind::Inode(i, p) if i.meta().is_dir() => vfs::cached_ino_at(i, &p.here(), path, follow),
            _ => return Err(-ENOTDIR),
        };
        if let Some(r) = hit {
            return r;
        }
    }
    match base_ino(dirfd, path)? {
        // 開いているディレクトリから (ルートからたどりなおさない)
        Some((dir, dir_path)) => vfs::lookup_at(&dir, &dir_path, path, follow).map(|(_, i)| i),
        None => vfs::resolve(&proc::current().files().cwd(), path, follow),
    }
}

/// at_path と同じものを探し、たどったパス (先頭 / なし) といっしょに返す (statx のマウント: vfs::mount_of)
pub fn at_full(dirfd: i64, path: &str, flags: u64) -> Result<(String, InodeRef), i64> {
    let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
    match base_ino(dirfd, path)? {
        Some((dir, dir_path)) => vfs::lookup_at(&dir, &dir_path, path, follow),
        None => vfs::lookup(&proc::current().files().cwd(), path, follow),
    }
}

/// dirfd + path のもの: マウントとその中のパス (Spot) と、inode (Linux の struct path)。変えるものは、これで 1 度だけ引く:
/// 見るもの (読むだけのマウントか、LSM の決まり) と変えるものをべつに引くと、あいだにほかのスレッドがパスの文字や fd を入れかえられる
fn target(dirfd: i64, path: &str, flags: u64) -> Result<(Spot, InodeRef), i64> {
    if !path.is_empty() {
        return at_full(dirfd, path, flags).map(|(p, i)| (Spot::new(p), i));
    }
    // 空のパスは、AT_EMPTY_PATH でなければ dirfd を見る前に ENOENT (Linux の getname)
    if flags & AT_EMPTY_PATH == 0 {
        return Err(-ENOENT);
    }
    if dirfd == AT_FDCWD {
        let cwd = proc::current().files().cwd();
        let ino = vfs::cwd_inode(&cwd)?;
        return Ok((Spot::new(cwd), ino));
    }
    file_of(dirfd as u64)?.borrow().node().map(|(i, p)| (p.clone(), i.clone())).ok_or_else(crate::why::inval)
}

/// 作る・消す・名前を変えるところ (vfs::parent_last)。空のパスは dirfd を見る前に ENOENT (Linux の getname)
fn last_at(dirfd: i64, path: &str) -> Result<vfs::Parent, i64> {
    let p = last_at_dead(dirfd, path)?;
    p.alive()?;
    Ok(p)
}

/// last_at と同じだが、親が消したディレクトリでも (dead) 答える: rename は . .. / の EBUSY と EXDEV を、名前を引く
/// (ENOENT) より先に見る
pub fn last_at_dead(dirfd: i64, path: &str) -> Result<vfs::Parent, i64> {
    if path.is_empty() {
        return Err(-ENOENT);
    }
    let start = base_ino(dirfd, path)?;
    vfs::parent_last(start, &proc::current().files().cwd(), path)
}

/// 作る・消すところの親のディレクトリを statc の表に覚えさせる: 次からは、大きなロックなしの作る・消す (fastdir.rs) が
/// それで親を引く
fn learn_parent(p: &vfs::Parent) {
    crate::statc::learn_dir(&alloc::format!("/{}", p.home()), &p.dir, mgtime(&p.dir));
}

/// 作るもの (mknod、symlink、link の新しい名前) の最後の名前: . と .. と / はもうあるもの (EEXIST)。name/ は
/// ディレクトリでないものには使えない (Linux の filename_create: あれば EEXIST、なければ ENOENT)。あれば EEXIST
/// (書けなくても、砂場でも: mkdir -p や create_dir_all がそれで「ある」とわかる)。block なら、中身のブロックのいるものを作る
fn new_name(p: &vfs::Parent, block: bool) -> Result<(), i64> {
    if p.last != vfs::Last::Norm {
        return Err(-EEXIST);
    }
    p.name_ok()?;
    p.dir.ready(vfs::Soon::Create(&p.name, block));
    let exists = p.dir.lookup(&p.name).is_ok();
    if exists {
        return Err(-EEXIST);
    }
    if p.slash {
        return Err(-ENOENT);
    }
    p.dir.no_new()
}

/// 開いているファイルが読むだけのマウントの下なら EROFS
fn writable_file(f: &FileRef) -> Result<(), i64> {
    match f.borrow().node() {
        Some((_, p)) => vfs::check_writable(&p.here()),
        None => Ok(()),
    }
}

/// LSM (パスの名前で決めるもの: AppArmor): たどったもの (full, ino) を、パスの決まりで (決まりのついたプロセスだけ:
/// security::path_mediated)
fn lsm_on(op: PathOp, full: &str, ino: &InodeRef) -> Result<(), i64> {
    if !crate::security::path_mediated() {
        return Ok(());
    }
    let m = ino.meta();
    crate::security::path_perm(op, full, m.is_dir(), m.uid)
}

/// LSM: 開いているファイルを、そのパスの決まりで (パイプやソケットなど名前のないものは見ない: Linux も path_mediated_fs で
/// ないもの)
pub fn lsm_file(op: PathOp, f: &FileRef) -> Result<(), i64> {
    if !crate::security::path_mediated() {
        return Ok(());
    }
    match f.borrow().node() {
        Some((i, p)) => lsm_on(op, &p.here(), i),
        None => Ok(()),
    }
}

/// 親ディレクトリのパス (先頭 / なし)
pub fn dir_of(full: &str) -> &str {
    full.rsplit_once('/').map_or("", |(d, _)| d)
}

/// 親ディレクトリに書ける (w と x) か。変えられない (chattr +i) ディレクトリは、Linux の inode_permission では許可を
/// 見る前に EPERM: 許可がなければここで EPERM に、あればファイルシステムが作る・消すところで (ext4 は読んでいる inode
/// の印で。ここで読みなおさない)
fn parent_writable(c: &Cred, parent: &InodeRef) -> Result<(), i64> {
    match c.check(&parent.meta(), PW | PX) {
        Err(e) if e == -cred::EACCES && parent.immutable() => Err(-cred::EPERM),
        r => r,
    }
}

/// 属性を変える (chmod、chown): 変えられないものと足すだけのものは EPERM (Linux の notify_change)
fn may_setattr(ino: &InodeRef) -> Result<(), i64> {
    if ino.guard_flags() != 0 {
        return Err(-cred::EPERM);
    }
    Ok(())
}

/// 名前を引いて調べてから、変えるまで (Linux のディレクトリの i_rwsem): そのあいだ、大きなロックなしの作る・消す (fastdir.rs) を
/// 入れない。前は、スティッキーなディレクトリで持ち主を見てから消すまでのあいだに、ほかの人がその名前を作りなおすと、その人の
/// ファイルを消せた。眠るとロックは手放すので、変えるすぐ前に still を
struct Names(Option<(crate::smp::FsGuard, u64)>);

impl Names {
    fn hold(dir: &InodeRef) -> Names {
        Names(dir.fast_stat().then(|| (crate::smp::fs_lock(), slept())))
    }

    /// 眠っていなければ Ok。眠ったなら、頭からやりなおす
    fn still(&self) -> Result<(), i64> {
        if self.0.as_ref().is_some_and(|h| h.1 != slept()) { Err(-vfs::ERESTART) } else { Ok(()) }
    }
}

/// いまのスレッドが CPU を手放した数
fn slept() -> u64 {
    let p = proc::current();
    p.nvcsw + p.nivcsw
}

/// sticky なディレクトリでは、消す/動かすのは持ち主 (ファイルかディレクトリ) か CAP_FOWNER だけ (Linux の __check_sticky)
fn sticky_ok(c: &Cred, parent: &InodeRef, name: &str) -> Result<(), i64> {
    let pm = parent.meta();
    if pm.mode & cred::S_ISVTX == 0 || c.fsuid == pm.uid {
        return Ok(());
    }
    let child = parent.lookup(name)?;
    if child.meta().uid == c.fsuid || c.capable(cred::CAP_FOWNER) { Ok(()) } else { Err(-cred::EPERM) }
}

/// ほかの人のファイルに、別の名前をつけてよいか (Linux の may_linkat): fs.protected_hardlinks なら、持ち主 (か CAP_FOWNER) と、
/// setuid などでないふつうのファイルを読み書きできる人だけ
fn may_linkat(ino: &InodeRef) -> Result<(), i64> {
    if vfs::PROTECTED_HARDLINKS.load(core::sync::atomic::Ordering::Relaxed) == 0 {
        return Ok(());
    }
    let (c, m) = (cred::current(), ino.meta());
    let odd = m.mode & S_IFMT != vfs::S_IFREG || m.mode & cred::S_ISUID != 0 || m.mode & (cred::S_ISGID | 0o010) == cred::S_ISGID | 0o010;
    if m.uid == c.fsuid || c.capable(cred::CAP_FOWNER) || !odd && vfs::may(ino, &m, c, cred::R | cred::W).is_ok() { Ok(()) } else { Err(-vfs::EPERM) }
}

/// 作ったものの持ち主を決める (setgid のディレクトリの下ならそのグループ)。ext4 は作るときに決めている
/// (Linux の inode_init_owner) ので、もう同じなら inode を書きなおさない
fn own_new(c: &Cred, parent: &InodeRef, ino: &InodeRef) -> Result<(), i64> {
    if parent.owns_new() {
        return Ok(());
    }
    let pm = parent.meta();
    let gid = if pm.mode & cred::S_ISGID != 0 { pm.gid } else { c.fsgid };
    let m = ino.meta();
    if m.uid != c.fsuid || m.gid != gid {
        ino.init_owner(c.fsuid, gid)?;
    }
    if pm.mode & cred::S_ISGID != 0 && m.is_dir() && m.mode & cred::S_ISGID == 0 {
        ino.set_mode(m.mode | cred::S_ISGID)?;
    }
    Ok(())
}

/// 一度に運ぶ大きさ
pub const CHUNK: usize = 64 * 1024;
/// 分けずに受けとるもの (Inode::whole_write) の 1 回の上限
const WHOLE_MAX: usize = 16 << 20;
const ENOMEM: i64 = 12;

/// 中身を 0 にしない n バイト (すぐ全部書きこむか、書いた分だけ使うところ用)。ヒープが取れなければ ENOMEM
/// (panic しない: heap::try_vec)
pub fn uninit(n: usize) -> Result<Vec<u8>, i64> {
    crate::heap::try_vec(n, false)
}

/// 待つことのないもの (ふつうのファイル、/dev/zero など、ディスク): 頼まれた分を最後まで運ぶ (Linux と同じ)。
/// パイプや端末やソケットは、1 回分 (届いている分) だけ
fn whole(f: &FileRef) -> bool {
    f.borrow().kind.seekable()
}

/// Linux の access_ok: 入れ物 (len バイト) がユーザーの番地からはみ出すなら EFAULT (中身のしらべより前に)
// [lockless]
pub fn access_ok(buf: usize, len: usize) -> Result<(), i64> {
    if buf.checked_add(len).is_none_or(|e| e > crate::arch::paging::MAXVA) { Err(-EFAULT) } else { Ok(()) }
}

/// 長い読み書きを分けて運ぶあいまに: 大きなロックを長く持っていればゆずる (proc::give_way)。シグナルが来ていれば true (そこまでで返る):
/// /dev/zero や /dev/urandom や端末はどのシグナルでも (read_zero、iterate_tty_write の signal_pending)、ほかは終わるものだけ
/// (generic_perform_write の fatal_signal_pending)。パイプは、待つところで見る。
/// at: 位置を決めた読み書き (pread、pwrite)。ファイルの位置を使う read は、ゆずるあいだも、ほかの read を待たせておく (file::hold_pos)。位置を使う write はゆずらない
fn pause(f: &FileRef, write: bool, at: bool) -> bool {
    let (pipe, ino, any) = match &f.borrow().kind {
        Kind::PipeRead(_) | Kind::PipeWrite(_) | Kind::PipeRw(_) => (true, false, false),
        Kind::Inode(..) => (false, true, false),
        k => (false, false, matches!(k, Kind::Zero | Kind::Random | Kind::Tty(_) | Kind::PtyMaster(_))),
    };
    if pipe {
        return false;
    }
    if !ino || at {
        proc::give_way();
    } else if !write {
        file::hold_pos(f, proc::give_way);
    }
    let p = proc::current();
    p.killed || if any { crate::signal::deliverable(p) } else { crate::signal::fatal_pending(p) }
}

/// Linux の rw_verify_area: 位置のあるもの (ファイル、ディレクトリ) の位置 + 長さが i64 をこえるなら EINVAL
/// (ext4 のディレクトリを読み終えると位置は i64::MAX)。読み書きの口のしらべ (EBADF) のあと、中身の前に。それから
/// security_file_permission (いまは AppArmor のソケットの見なおし)
fn verify_area(f: &FileRef, len: usize, write: bool) -> Result<(), i64> {
    let pos = {
        let b = f.borrow();
        if matches!(b.kind, Kind::Inode(..)) && (b.offset as i64).checked_add(len.min(i64::MAX as usize) as i64).is_none() {
            return Err(crate::why::inval());
        }
        b.offset as u64
    };
    crate::security::file_permission(f, write)?;
    // fanotify の許し (Linux の rw_verify_area の fsnotify_file_area_perm: 中身の前の FAN_PRE_ACCESS、読むなら
    // FAN_ACCESS_PERM)
    file::rw_perm(f, write, pos, len)?;
    Ok(())
}

pub fn read(fd: u64, buf: usize, len: usize) -> R {
    read_flags(fd, buf, len, 0, false, len)
}

// preadv2 / pwritev2 の flags (RWF_*)。Linux 7.2 の kiocb_set_rw_flags と同じ決まり (rwf_check)
pub const RWF_HIPRI: u32 = 0x01;
pub const RWF_DSYNC: u32 = 0x02;
pub const RWF_SYNC: u32 = 0x04;
pub const RWF_NOWAIT: u32 = 0x08;
pub const RWF_APPEND: u32 = 0x10;
pub const RWF_NOAPPEND: u32 = 0x20;
pub const RWF_ATOMIC: u32 = 0x40;
pub const RWF_DONTCACHE: u32 = 0x80;
pub const RWF_NOSIGNAL: u32 = 0x100;
const RWF_SUPPORTED: u32 = 0x1ff;

/// flags のしらべ (Linux の kiocb_set_rw_flags の順。ディレクトリなど read_iter のないものは do_loop_readv_writev)。
/// aios がえらんだちがい (pipe-nowait): パイプの NOWAIT は、splice や tee に使ったあとも効く (Linux は splice に使った
/// パイプの FMODE_NOWAIT を消し、それからは EOPNOTSUPP。aios のパイプは splice でも写しを入れるので、待つことがない)。
/// doc/linux.md の「aios がえらんだちがい」
/// 知らないものは EOPNOTSUPP、APPEND と NOAPPEND はいっしょに使えない (EINVAL)、NOWAIT は待たないでできるもの
/// (Linux の FMODE_NOWAIT: ext4 のファイル、パイプ、/dev/null /dev/zero /dev/random、ブロックデバイス、ソケット。
/// tmpfs や端末はちがう) だけ、ATOMIC は書くだけで、ちぎれずに書けるブロック装置とファイル (FMODE_CAN_ATOMIC_WRITE:
/// FileOps::atomic_unit と Inode::atomic_unit) だけ、DONTCACHE は ext4 だけ (FOP_DONTCACHE)。
/// ext4 のバッファ書きは NOWAIT ではできない (ext4_buffered_write_iter)
fn rwf_check(f: &FileRef, flags: u32, write: bool) -> Result<(), i64> {
    const EOPNOTSUPP: i64 = 95;
    if flags == 0 {
        return Ok(());
    }
    let b = f.borrow();
    let (reg, dir, cached) = match &b.kind {
        Kind::Inode(i, _) => {
            let m = i.meta().mode & S_IFMT;
            (m == vfs::S_IFREG, m == vfs::S_IFDIR, i.page_cacheable())
        }
        _ => (false, false, false),
    };
    // read_iter / write_iter のないもの (ディレクトリ、inotify、fanotify、eventfd の書きなど) は do_loop_readv_writev
    if (dir || b.kind.rw_iter(write) == Some(false)) && flags & !RWF_HIPRI != 0 {
        return Err(-EOPNOTSUPP);
    }
    if flags & !RWF_SUPPORTED != 0 {
        return Err(-EOPNOTSUPP);
    }
    if flags & RWF_APPEND != 0 && flags & RWF_NOAPPEND != 0 {
        return Err(crate::why::inval());
    }
    if flags & RWF_NOWAIT != 0 {
        let ok = match &b.kind {
            Kind::Inode(..) => reg && cached,
            Kind::PipeRead(_) | Kind::PipeWrite(_) | Kind::PipeRw(_) | Kind::Null | Kind::Zero | Kind::Random => true,
            Kind::Ops(o) => o.nowait(),
            _ => false,
        };
        if !ok {
            return Err(-EOPNOTSUPP);
        }
    }
    let can_atomic = || match &b.kind {
        Kind::Ops(o) => o.atomic_unit().is_some(),
        Kind::Inode(i, _) => reg && i.atomic_unit().is_some(),
        _ => false,
    };
    if flags & RWF_ATOMIC != 0 && !(write && can_atomic()) {
        return Err(-EOPNOTSUPP);
    }
    if flags & RWF_DONTCACHE != 0 && !(reg && cached) {
        return Err(-EOPNOTSUPP);
    }
    if write && flags & RWF_NOWAIT != 0 && reg {
        return Err(-EOPNOTSUPP);
    }
    Ok(())
}

/// 開いたものの中身の操作 (FileOps: ソケットなど)。借りたままにしないように写して
pub fn ops_of(f: &FileRef) -> Option<alloc::rc::Rc<dyn file::FileOps>> {
    match &f.borrow().kind {
        Kind::Ops(o) => Some(o.clone()),
        _ => None,
    }
}

/// ソケット (sockfs の inode) の持ち主と許可 (fstat、fchmod、fchown、utimensat: FileOps::owner_mode があるもの)
struct SockFs(alloc::rc::Rc<dyn file::FileOps>, (u32, u32, u32));

impl SockFs {
    fn of(f: &FileRef) -> Option<SockFs> {
        let o = ops_of(f)?;
        let om = o.owner_mode()?;
        Some(SockFs(o, om))
    }

    fn owner_mode(&self) -> (u32, u32, u32) {
        self.1
    }

    fn set_owner_mode(&self, uid: Option<u32>, gid: Option<u32>, mode: u32) {
        self.0.set_owner_mode(uid, gid, mode);
    }

    fn touch(&self, mtime: Option<u64>) {
        self.0.touch(mtime);
    }
}

/// パイプの読む口なら、小包の箱が入ることがあるか (パイプでなければ None)
fn pipe_packets(f: &FileRef) -> Option<bool> {
    match &f.borrow().kind {
        Kind::PipeRead(p) | Kind::PipeRw(p) => Some(p.borrow().packets),
        _ => None,
    }
}

/// パイプや socketpair にいま中身があれば、読める長さ (わからないもの (端末など) は、あるものとして usize::MAX)
fn stream_has_data(f: &FileRef) -> Option<usize> {
    match &f.borrow().kind {
        Kind::PipeRead(p) | Kind::PipeRw(p) => Some(p.borrow().next_len()).filter(|&n| n > 0),
        Kind::Ops(o) => o.has_data().then_some(usize::MAX),
        _ => Some(usize::MAX),
    }
}

/// NOWAIT (noio) と DONTCACHE の区間で、o のここから left バイトを読む f を
fn read_wrapped<T>(o: &FileRef, left: usize, flags: u32, f: impl FnOnce() -> T) -> T {
    let advice = o.borrow().advice;
    let hint = vfs::FaultRa { rand: advice == 1, seq: advice == 2, want: left.div_ceil(4096), ..vfs::FaultRa::NONE };
    let f = || proc::read_hinted(hint, f);
    match (flags & RWF_NOWAIT != 0, flags & RWF_DONTCACHE != 0) {
        (true, true) => proc::noio(|| proc::dontcache(f)),
        (true, false) => proc::noio(f),
        (false, true) => proc::dontcache(f),
        (false, false) => f(),
    }
}

/// 書く: DONTCACHE の区間で f を (書いたページをページキャッシュに残さない: vm::file_written。Linux は書き出したあとに捨てる)
fn write_wrapped<T>(flags: u32, f: impl FnOnce() -> T) -> T {
    if flags & RWF_DONTCACHE != 0 { proc::dontcache(f) } else { f() }
}

/// ユーザーの src から dst に、さわれないところの前まで写す。写した長さ (Linux の copy_from_user は、のこりを返す)
fn in_some(dst: &mut [u8], src: usize) -> usize {
    let pt = proc::current().pt();
    if pt.copy_in(dst, src).is_some() {
        return dst.len();
    }
    let mut at = 0;
    while at < dst.len() {
        let n = page_left(src.wrapping_add(at)).min(dst.len() - at);
        if pt.copy_in(&mut dst[at..at + n], src.wrapping_add(at)).is_none() {
            break;
        }
        at += n;
    }
    at
}

/// src をユーザーの dst に、書けないところの前まで写す。写した長さ (Linux の copy_to_user)
fn out_some(dst: usize, src: &[u8]) -> usize {
    let pt = proc::current().pt();
    if pt.copy_out(dst, src).is_some() {
        return src.len();
    }
    let mut at = 0;
    while at < src.len() {
        let n = page_left(dst.wrapping_add(at)).min(src.len() - at);
        if pt.copy_out(dst.wrapping_add(at), &src[at..at + n]).is_none() {
            break;
        }
        at += n;
    }
    at
}

/// va から、そのページの終わりまでの長さ
fn page_left(va: usize) -> usize {
    crate::memlayout::PGSIZE - va % crate::memlayout::PGSIZE
}

/// 途中からさわれない入れ物でも、さわれるところまで書くもの: ふつうのファイル (ext4、tmpfs、FUSE。Linux の
/// generic_perform_write)。/proc や /sys などの文字のファイルは、まるごと EFAULT。パイプは箱ごと (write_flags)
fn cuts_short(f: &FileRef) -> bool {
    match &f.borrow().kind {
        Kind::Inode(i, _) => i.holds_data() && i.meta().mode & S_IFMT == vfs::S_IFREG,
        // 混ぜるだけの /dev/urandom も (write_pool_user)
        Kind::Random => true,
        _ => false,
    }
}

/// write で入れ物を見ないもの (/dev/full)
fn nowhere(f: &FileRef) -> bool {
    matches!(&f.borrow().kind, Kind::Ops(o) if o.blind_write())
}

/// 書いたことにするだけのもの (Linux の write_null: 長さをそのまま返す。前は、とても長い pwrite を 64 KiB ずつ、大きな
/// ロックを持ったまま、終わりまで数えていた)
fn sinks(f: &FileRef) -> bool {
    matches!(f.borrow().kind, Kind::Null | Kind::Zero)
}

/// ページキャッシュを通すふつうのファイルなら、その inode
fn cached_inode(f: &FileRef) -> Option<InodeRef> {
    match &f.borrow().kind {
        Kind::Inode(i, _) if i.page_cacheable() && i.meta().mode & S_IFMT == vfs::S_IFREG => Some(i.clone()),
        _ => None,
    }
}

/// read の中身。flags は preadv2 の RWF_* (NOWAIT: ふつうのファイルはキャッシュになければ EAGAIN。そのときそのページを
/// 読んでおく (Linux は先読みを出す) ので、次は読める。DONTCACHE: 新しく読んだものを残さない)。dontwait は readv の
/// 2 つめからの入れ物 (パイプなら、1 つめに入った分で返る: Linux の pipe_read)
/// RWF_NOWAIT の読みがキャッシュになくて EAGAIN になったとき (Linux の先読みのかわり): pos から len バイト (128 KiB まで)
/// のページをみな読んでおく (次の NOWAIT で読める。ディスクでつながっていないページも)
fn nowait_kick(ino: &InodeRef, pos: usize, len: usize) {
    let mut one = [0u8; 1];
    let end = pos.saturating_add(len.min(128 * 1024));
    let mut p = pos;
    while p < end {
        if !matches!(file::read_sleepable(ino, p, &mut one), Ok(1)) {
            break;
        }
        p = (p / 4096 + 1) * 4096;
    }
}

/// ra: NOWAIT で読めなかったときに読んでおく長さ (readv / preadv2 は入れ物みなの長さ: Linux の先読みは頼まれた全部)
fn read_flags(fd: u64, buf: usize, len: usize, flags: u32, dontwait: bool, ra: usize) -> R {
    const EAGAIN: i64 = 11;
    let f = file_of(fd)?;
    file::rw_mode(&f, false)?;
    access_ok(buf, len)?;
    verify_area(&f, len, false)?;
    let len = len.min(MAX_RW_COUNT);
    // ソケット (FileOps::readv)
    if let Some(r) = ops_of(&f).and_then(|o| o.readv(&f, &[(buf, len)], flags & RWF_NOWAIT != 0 || dontwait)) {
        return r;
    }
    // パイプから 0 バイト: 何もないときも待たずに 0 (Linux の pipe_read)
    if len == 0 && matches!(f.borrow().kind, Kind::PipeRead(_) | Kind::PipeRw(_)) {
        return if f.borrow().readable() { Ok(0) } else { Err(-EBADF) };
    }
    let whole = whole(&f);
    // ふつうのファイルは、読んだ分 (n) をかならず埋める (穴も 0 で)。パイプと socketpair も取りだした分だけ。
    // これらは 0 で埋めておかなくてよい (IPC の小さな read のたびに 64 KiB を埋めると重い)
    let inode = matches!(f.borrow().kind, Kind::Inode(..) | Kind::PipeRead(_) | Kind::PipeRw(_)) || matches!(&f.borrow().kind, Kind::Ops(o) if o.exact_read());
    let nowait = flags & RWF_NOWAIT != 0 || dontwait;
    let file = if flags & (RWF_NOWAIT | RWF_DONTCACHE) != 0 { cached_inode(&f) } else { None };
    // パイプなどから取り出したものは戻せないので、中身があるなら、入れ物にさわれるかを先に確かめる (さわれなければ
    // EFAULT で、中身はそのまま。空なら read のとおり EAGAIN か待つ)。パイプは箱ごとで、まるごとさわれる箱まで (Linux の
    // anon_pipe_read。readv と writev は、えらんだちがい pipe-fault)
    let stream = !f.borrow().kind.seekable();
    let mut done = 0;
    loop {
        let mut want = (len - done).min(CHUNK);
        if stream && let Some(have) = stream_has_data(&f) {
            // パイプは、いまある分をみな 1 回で (大きくしたパイプは 1 MiB まで: Linux の pipe_read)
            let pipe = pipe_packets(&f);
            if pipe.is_some() {
                want = (len - done).min(have).min(1 << 20);
            }
            let room = proc::current().pt().reachable(buf + done, want, true);
            if room < want {
                // パイプのほか (端末など) は、みなさわれなければ EFAULT
                want = match &f.borrow().kind {
                    Kind::PipeRead(p) | Kind::PipeRw(p) => p.borrow().boxes(want, room),
                    _ => 0,
                };
                if want == 0 {
                    if done == 0 {
                        return Err(-EFAULT);
                    }
                    break;
                }
            }
        }
        let mut tmp = crate::heap::try_vec(want, !inode)?;
        let r = match &file {
            Some(ino) => {
                let pos = f.borrow().offset;
                let r = read_wrapped(&f, len - done, flags, || file::read_opt(&f, &mut tmp, nowait));
                if flags & RWF_NOWAIT != 0 && r == Err(-EAGAIN) {
                    nowait_kick(ino, pos, ra.max(len) - done);
                }
                r
            }
            None if stream => file::read_opt(&f, &mut tmp, nowait),
            None => read_wrapped(&f, len - done, 0, || file::read_opt(&f, &mut tmp, nowait)),
        };
        let n = match r {
            Ok(n) => n,
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        };
        // 途中から入れ物に書けない: 書けたところまで読んだことにする (何も書けなければ EFAULT。Linux の copy_to_iter)
        // 長い read は、写すあいだにゆずることがある (proc::give_way): ファイルの位置は、ほかの read を待たせておく
        let mut k = 0;
        if len > CHUNK && matches!(f.borrow().kind, Kind::Inode(..)) {
            file::hold_pos(&f, || k = out_some(buf + done, &tmp[..n]));
        } else {
            k = out_some(buf + done, &tmp[..n]);
        }
        done += k;
        if k < n {
            if matches!(f.borrow().kind, Kind::Inode(..)) {
                f.borrow_mut().offset -= n - k;
            }
            if done == 0 {
                return Err(-EFAULT);
            }
            break;
        }
        if !whole || n < tmp.len() || done >= len || pause(&f, false, false) {
            break;
        }
    }
    Ok(done as i64)
}

pub fn write(fd: u64, buf: usize, len: usize) -> R {
    write_flags(fd, buf, len, 0, None)
}

/// 内側の書きこみ (writev と pwritev の 1 つずつ) につける印: ディスクまで書くのは、呼んだほうがおわりに 1 度
const SYNC_LATER: u32 = 1 << 31;

/// O_DSYNC (O_SYNC はこのビットもふくむ)
const O_DSYNC: u32 = 0o10000;

/// 書けたら、RWF_DSYNC / RWF_SYNC か、O_DSYNC / O_SYNC のついたファイル (open か F_SETFL) なら、ディスクまで書いて
/// から戻る (Linux の generic_write_sync: IOCB_DSYNC は RWF_DSYNC と f_flags の O_DSYNC から。パイプやソケットの
/// O_DSYNC は何もしない)。ディスクへ書けなければ、書いた数でなくそのエラー (Linux と同じ。fsync-error-sticky)
fn write_sync(f: &FileRef, flags: u32, done: usize) -> Result<(), i64> {
    if done == 0 || flags & SYNC_LATER != 0 {
        return Ok(());
    }
    // O_SYNC は __O_SYNC (0o4000000) と O_DSYNC。RWF_SYNC か O_SYNC ならデータだけでなく (Linux の IOCB_SYNC: fsync の
    // datasync が 0)
    let (dsync, full) = {
        let b = f.borrow();
        (b.flags & O_DSYNC != 0 && matches!(b.kind, Kind::Inode(..)), b.flags & 0o4000000 != 0)
    };
    if flags & (RWF_DSYNC | RWF_SYNC) != 0 || dsync {
        sync_file(f, Some(!(full || flags & RWF_SYNC != 0)))?;
    }
    Ok(())
}

/// write の中身。append: Some(true) で終わりに (RWF_APPEND)、Some(false) で O_APPEND でも位置に (RWF_NOAPPEND)。
/// RWF_NOSIGNAL: 読み手のいないパイプでも SIGPIPE を送らない。RWF_DSYNC / SYNC: 書けたらディスクに書く。
/// RWF_NOWAIT: パイプなら待たない (ふつうのファイルは rwf_check で EOPNOTSUPP)
fn write_flags(fd: u64, buf: usize, len: usize, flags: u32, append: Option<bool>) -> R {
    let f = file_of(fd)?;
    file::rw_mode(&f, true)?;
    access_ok(buf, len)?;
    verify_area(&f, len, true)?;
    let len = len.min(MAX_RW_COUNT);
    // ソケット (FileOps::writev)
    if let Some(r) = ops_of(&f).and_then(|o| o.writev(&f, &[(buf, len)], flags & RWF_NOWAIT != 0, flags & RWF_NOSIGNAL != 0)) {
        return r;
    }
    // パイプと端末も、頼まれた分を終わりまで (Linux の pipe_write と iterate_tty_write は、短く返さない。待たないものは、
    // 入らなくなったところまで)。前は 64 KiB で戻っていて、残りを書きなおさないプログラム (uutils の dd) のデータが欠けた
    let whole = whole(&f) || matches!(&f.borrow().kind, Kind::PipeWrite(_) | Kind::PipeRw(_) | Kind::Tty(_) | Kind::PtyMaster(_));
    // 読み手のいないパイプは、入れ物を写す前に EPIPE (Linux の pipe_write: さわれない入れ物でも EPIPE が先。0 バイトは 0)
    if len > 0 && pipe_dead(&f) {
        return Err(broken_pipe(flags));
    }
    // ふつうのファイルは、入れ物を写す前に setuid / setgid を落とす (Linux の file_modified は generic_perform_write の
    // 前: さわれない入れ物で EFAULT になっても落ちている。pwrite も同じ)
    let ino = match &f.borrow().kind {
        Kind::Inode(i, _) if len > 0 && f.borrow().writable() => Some(i.clone()),
        _ => None,
    };
    if let Some(i) = ino {
        vfs::drop_privs_first(&i)?;
    }
    if sinks(&f) {
        return Ok(len as i64);
    }
    let nowhere = nowhere(&f);
    // 分けずに 1 回で受けとるもの (AppArmor の .load。Inode::whole_write) は、16 MiB まで長さぶんをみな
    let (mut chunk, shrink) = match &f.borrow().kind {
        Kind::Inode(i, _) if i.whole_write() => {
            if len > WHOLE_MAX {
                return Err(-ENOMEM);
            }
            (len.max(1), false)
        }
        // ふつうのファイルも 16 MiB までは 1 回で (Linux の i_rwsem のように、1 回の write がまとまって書かれる:
        // 分けると、O_APPEND の大きな write のあいだに、ほかの (大きなロックなしの) 書きたしが入って記録がまざった)。
        // メモリが足りなければ、入るだけずつ (vm::free_room)
        Kind::Inode(..) => (len.clamp(1, WHOLE_MAX), true),
        _ => (CHUNK, false),
    };
    let mut done = 0;
    loop {
        vfs::balance_dirty();
        if shrink {
            chunk = chunk.min(crate::vm::free_room((len - done).min(chunk)).max(1));
        }
        let mut tmp = match uninit((len - done).min(chunk)) {
            // 入れ物がとれなければ、いままでどおり 64 KiB ずつ
            Err(_) if shrink && chunk > CHUNK => {
                chunk = CHUNK;
                continue;
            }
            // それまでに書けた分があれば、その数 (Linux と同じ)
            Err(_) if done > 0 => break,
            r => r?,
        };
        let mut cut = false;
        match in_some(&mut tmp, buf + done) {
            n if n == tmp.len() || nowhere => {}
            // さわれるところまで (Linux の generic_perform_write)
            n if n > 0 && cuts_short(&f) => {
                tmp.truncate(n);
                cut = true;
            }
            // パイプは、まるごとさわれる箱まで (Linux の anon_pipe_write)
            n if n >= crate::memlayout::PGSIZE && matches!(f.borrow().kind, Kind::PipeWrite(_) | Kind::PipeRw(_)) => {
                tmp.truncate(n - n % crate::memlayout::PGSIZE);
                cut = true;
            }
            _ if done > 0 => break,
            _ => return Err(-EFAULT),
        }
        let r = file::write_opt2(&f, &tmp, flags & RWF_NOWAIT != 0, append);
        // AF_UNIX のソケットは unix.rs で (SOCK_STREAM だけ: Linux の unix_stream_sendmsg)
        if r == Err(-file::EPIPE) && !matches!(&f.borrow().kind, Kind::Ops(o) if o.own_sigpipe()) {
            broken_pipe(flags);
        }
        let n = match r {
            Ok(n) => n,
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        };
        done += n;
        if !whole || n < tmp.len() || done >= len || cut || pause(&f, true, false) {
            break;
        }
    }
    // パイプにとちゅうまで書いて、待つあいだに読み手がいなくなった: 書けた数を返すが、SIGPIPE も (Linux の anon_pipe_write)
    if done > 0 && done < len && pipe_dead(&f) {
        broken_pipe(flags);
    }
    write_sync(&f, flags, done)?;
    Ok(done as i64)
}

/// 位置を決めて読み書きするもの (pread64、pwrite64、preadv、pwritev) の fd。たしかめる順は Linux 7.4 の ksys_pread64 と
/// do_preadv: fd がない (O_PATH も) は EBADF、負の off は EINVAL、位置のないもの (パイプ、ソケット) は ESPIPE、読めない・
/// 書けないものは EBADF (7.3 までは負の off の EINVAL がいちばん先)。符号のない位置のファイル (/dev/mem) は aios にない
fn positional(fd: u64, off: i64, write: bool) -> Result<FileRef, i64> {
    let f = file_of(fd)?;
    {
        let b = f.borrow();
        if b.flags & file::O_PATH != 0 {
            return Err(-EBADF);
        }
        if off < 0 {
            return Err(crate::why::inval());
        }
        if !b.kind.seekable() || write && matches!(&b.kind, Kind::Inode(i, _) if i.no_pwrite()) {
            return Err(-file::ESPIPE);
        }
        if !(if write { b.writable() } else { b.readable() }) {
            return Err(-EBADF);
        }
    }
    Ok(f)
}

/// ふつうのファイルなら、その inode と開いたときのパス (inotify)
pub fn inode_path(f: &FileRef) -> Option<(InodeRef, String)> {
    match &f.borrow().kind {
        Kind::Inode(i, p) => Some((i.clone(), p.here().into_owned())),
        _ => None,
    }
}

pub fn pread(fd: u64, buf: usize, len: usize, off: i64) -> R {
    let f = positional(fd, off, false)?;
    access_ok(buf, len)?;
    verify_pos(off, len)?;
    // 読む許し (Linux の vfs_read の rw_verify_area) は 1 度だけ: pread_flags は preadv が入れ物ごとに呼ぶ
    file::rw_perm(&f, false, off as u64, len)?;
    pread_flags(fd, buf, len, off, 0, len)
}

/// pread の中身 (flags は read_flags と同じ)
fn pread_flags(fd: u64, buf: usize, len: usize, off: i64, flags: u32, ra: usize) -> R {
    const EAGAIN: i64 = 11;
    let f = positional(fd, off, false)?;
    let len = len.min(MAX_RW_COUNT);
    let ino = inode_path(&f);
    if ino.as_ref().is_some_and(|(i, _)| i.meta().mode & S_IFMT == vfs::S_IFDIR) {
        return Err(-EISDIR);
    }
    // 頼まれた分を終わりまで、64 KiB ずつ (read と同じ。Linux も、ふつうのファイルでは短く返さない)。
    // ふつうのファイルは、開いたファイルを借りずに読む (ディスクを眠って待つことがある)
    let mut done = 0;
    while done < len {
        let mut tmp = uninit((len - done).min(CHUNK))?;
        let pos = off as usize + done;
        let r = match &ino {
            Some((i, _)) if i.page_cacheable() => {
                let r = read_wrapped(&f, len - done, flags, || file::read_sleepable(i, pos, &mut tmp));
                // NOWAIT でキャッシュになかった: 読もうとしたところを読んでおいて (Linux の先読みのかわり)、EAGAIN
                if flags & RWF_NOWAIT != 0 && r == Err(-EAGAIN) {
                    nowait_kick(i, pos, ra.max(len) - done);
                }
                r
            }
            Some((i, _)) => file::pread_inode(&f, i, pos, &mut tmp),
            None => file::pread_dev(&f, pos, &mut tmp),
        };
        let n = match r {
            Ok(n) => n,
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        };
        // 知らせのあるファイル (cgroup) を位置 0 から読んだ: この口の印を消す (Linux の kernfs_seq_show)
        if !tmp.is_empty() && ino.as_ref().is_some_and(|(i, _)| i.poll_event().is_some()) {
            f.borrow_mut().poll_read(pos, n);
        }
        let k = out_some(buf + done, &tmp[..n]);
        done += k;
        if k < n && done == 0 {
            return Err(-EFAULT);
        }
        if k < tmp.len() || (done < len && pause(&f, false, true)) {
            break;
        }
    }
    if let Some((i, path)) = &ino
        && done > 0
        && !f.borrow().nonotify
    {
        inotify::file_event(path, i, inotify::IN_ACCESS);
    }
    if let Some((i, path)) = &ino
        && len > 0
    {
        let flags = f.borrow().flags;
        vfs::file_accessed(i, path, flags);
    }
    Ok(done as i64)
}

pub fn pwrite(fd: u64, buf: usize, len: usize, off: i64) -> R {
    let f = positional(fd, off, true)?;
    access_ok(buf, len)?;
    verify_pos(off, len)?;
    // 中身の前の許し (Linux の vfs_write の rw_verify_area) は 1 度だけ: pwrite_flags は pwritev が入れ物ごとに呼ぶ
    file::rw_perm(&f, true, off as u64, len)?;
    pwrite_flags(fd, buf, len, off, 0)
}

/// pwrite の中身 (RWF_DSYNC / SYNC: 書けたらディスクに書く)
fn pwrite_flags(fd: u64, buf: usize, len: usize, off: i64, flags: u32) -> R {
    let f = positional(fd, off, true)?;
    let len = len.min(MAX_RW_COUNT);
    if sinks(&f) {
        return Ok(len as i64);
    }
    // 開いたときのパス (inotify のため) は写さない: 書けたあとに借りる
    let ino = match &f.borrow().kind {
        Kind::Inode(i, _) => Some(i.clone()),
        _ => None,
    };
    // aios がえらんだちがい (pwrite-append): O_APPEND で開いたものにも off に書く (POSIX)。Linux は O_APPEND なら
    // off を見ずに終わりに書く (pwrite(2) の BUGS が POSIX とちがうと書いている)。doc/linux.md の「aios がえらんだちがい」
    if let Some(i) = &ino
        && len > 0
    {
        vfs::drop_privs_first(i)?;
    }
    // ふつうのファイルは 16 MiB までは 1 回で (write_flags と同じ: 1 回の pwrite がまとまって書かれる)
    let mut chunk = if ino.is_some() { len.clamp(1, WHOLE_MAX) } else { CHUNK };
    let nowhere = nowhere(&f);
    let mut done = 0;
    while done < len {
        vfs::balance_dirty();
        if ino.is_some() {
            chunk = chunk.min(crate::vm::free_room((len - done).min(chunk)).max(1));
        }
        let mut tmp = match uninit((len - done).min(chunk)) {
            Err(_) if chunk > CHUNK => {
                chunk = CHUNK;
                continue;
            }
            // それまでに書けた分があれば、その数 (write_flags と同じ。下の EFAULT も)
            Err(_) if done > 0 => break,
            r => r?,
        };
        let mut cut = false;
        match in_some(&mut tmp, buf + done) {
            n if n == tmp.len() || nowhere => {}
            n if n > 0 && cuts_short(&f) => {
                tmp.truncate(n);
                cut = true;
            }
            _ if done > 0 => break,
            _ => return Err(-EFAULT),
        }
        let r = match &ino {
            Some(i) => {
                let pos = off as usize + done;
                i.ready(vfs::Soon::Write(Some(pos), tmp.len()));
                vfs::fsize_write(i, pos, tmp.len()).and_then(|n| vfs::write_sealed(i, pos, n).and_then(|n| i.write_at(pos, &tmp[..n])))
            }
            None => file::pwrite_dev(&f, off as usize + done, &tmp),
        };
        let n = match r {
            Ok(n) => n,
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        };
        done += n;
        if n < tmp.len() || cut || (done < len && pause(&f, true, true)) {
            break;
        }
    }
    if let Some(i) = &ino
        && done > 0
        && !f.borrow().nonotify
        && let Kind::Inode(_, path) = &f.borrow().kind
    {
        inotify::file_event(&path.here(), i, inotify::IN_MODIFY);
    }
    write_sync(&f, flags, done)?;
    Ok(done as i64)
}

/// fsync / fdatasync / syncfs (fs): 書き残しをみな書く (aios はファイルごとに分けない)。Linux と同じく、
/// fd がない (O_PATH も) なら EBADF、fsync のできないもの (パイプ、端末、ソケット、/dev/null など) は EINVAL
/// (syncfs はそのファイルシステムを書くだけなので、よい)
pub fn fsync(fd: u64, fs: bool, datasync: bool) -> R {
    let f = file_of(fd)?;
    {
        let b = f.borrow();
        if b.flags & file::O_PATH != 0 {
            return Err(-EBADF);
        }
        if !fs && !b.kind.positional() {
            return Err(crate::why::inval());
        }
    }
    // syncfs は、そのファイルシステムの FUSE の MAP_SHARED で書いたページと書き戻しのキャッシュも (眠って WRITE。
    // しくじればそのエラー: Linux の s_wb_err)
    if fs {
        let id = f.borrow().node().map(|(i, _)| i.id().0);
        if let Some(id) = id {
            crate::vm::sync_sleepy(Some(id))?;
        }
    }
    // syncfs も同じ (Linux の f_sb_err は 1 度だけ)。fsync と fdatasync はファイルごとにも (FUSE の FSYNC)
    sync_file(&f, (!fs).then_some(datasync)).map(|_| 0)
}

/// f のファイルシステムを書いて待ち (sync_alone でなければ、みなを: vfs::sync_all_wait)、しくじっていればそのエラー。aios がえらんだ
/// ちがい (fsync-error-sticky): 書けなかったページはのこるので、書けるまで毎回エラーを返す (vfs::sync_error)。
/// file が Some(datasync) なら、ファイルごとに受けるファイルシステム (FUSE: Inode::fsync_file) にも (Linux の
/// f_op->fsync。sync_file_range と syncfs はしない)
pub fn sync_file(f: &FileRef, file: Option<bool>) -> Result<(), i64> {
    let ino = match &f.borrow().kind {
        Kind::Inode(i, _) => Some(i.clone()),
        _ => None,
    };
    if let Some(i) = &ino
        && i.sync_alone()
    {
        return vfs::sync_one_wait(i, file);
    }
    // ディスク (区画) の fsync と fdatasync は、ファイルシステムでなくディスクの書きこみのキャッシュを (Linux の
    // blkdev_fsync。aios はディスクに書けばディスクへ出ている)
    let bdev = match &f.borrow().kind {
        Kind::Ops(o) if file.is_some() && o.bdev().is_some() => Some(o.clone()),
        _ => None,
    };
    if let Some(o) = bdev {
        return o.fsync();
    }
    let errs = vfs::sync_all_wait();
    let Some(i) = ino else { return Ok(()) };
    vfs::sync_error(&i, &errs)?;
    match file.and_then(|d| i.fsync_file(d)) {
        Some(r) => r,
        None => Ok(()),
    }
}

/// sync_file_range(fd, offset, nbytes, flags) (Linux の fs/sync.c)。書き出しを頼む (SYNC_FILE_RANGE_WRITE) なら、aios は
/// fsync と同じく、みなを書いて待つ (範囲は見ない。WAIT_BEFORE と WAIT_AFTER だけなら何もしない)。Linux の順: fd
/// (O_PATH も EBADF)、flags、範囲 (負か、あふれれば EINVAL。nbytes 0 は終わりまで)、ふつうのファイル・ディレクトリ・
/// ディスクでなければ (パイプ、ソケット、/dev/null など) ESPIPE。PostgreSQL の initdb と checkpointer が使う
pub fn sync_file_range(fd: u64, off: i64, n: i64, flags: u64) -> R {
    const ESPIPE: i64 = 29;
    const WAIT_BEFORE: u64 = 1;
    const WRITE: u64 = 2;
    const WAIT_AFTER: u64 = 4;
    let f = file_of(fd)?;
    if f.borrow().flags & file::O_PATH != 0 {
        return Err(-EBADF);
    }
    if flags & !(WAIT_BEFORE | WRITE | WAIT_AFTER) != 0 {
        return Err(crate::why::inval());
    }
    if off < 0 || off.checked_add(n).is_none_or(|e| e < 0 || e < off) {
        return Err(crate::why::inval());
    }
    if !f.borrow().kind.positional() {
        return Err(-ESPIPE);
    }
    if flags & WRITE != 0 {
        sync_file(&f, None)?;
    }
    Ok(0)
}

/// ino のどのページがメモリにあるかを見てよいか (mincore と cachestat: Linux の can_do_mincore。ほかの人が何を読んだかが
/// わかるので): 持ち主 (か CAP_FOWNER) か、書くために開ける人
pub fn may_see_cache(ino: &InodeRef) -> bool {
    let (m, c) = (ino.meta(), cred::current());
    let plain = matches!(m.mode & S_IFMT, vfs::S_IFREG | vfs::S_IFDIR | vfs::S_IFLNK);
    c.owns(&m) || !(plain && vfs::sb_readonly(ino.id().0)) && !ino.immutable() && vfs::may(ino, &m, c, cred::W).is_ok()
}

/// cachestat(fd, {off, len}, 答え, flags) (Linux の mm/filemap.c): ファイルの off から len バイト (0 なら終わりまで) の
/// ページのうち、メモリにあるもの、まだ書いていないもの、いま書いているもの、メモリが足りなくて捨てたもの (nr_evicted と、
/// そのうちさっきの nr_recently_evicted。ext4 だけ: workingset.rs) の数
pub fn cachestat(fd: u64, range: usize, to: usize, flags: u32) -> R {
    let f = file_of(fd)?;
    if f.borrow().flags & file::O_PATH != 0 {
        return Err(-EBADF);
    }
    let mut b = [0u8; 16];
    proc::current().pt().copy_in(&mut b, range).ok_or(-EFAULT)?;
    let (off, len) = (u64::from_le_bytes(b[..8].try_into().unwrap()), u64::from_le_bytes(b[8..].try_into().unwrap()));
    let (writable, ino) = {
        let b = f.borrow();
        (b.writable(), b.node().map(|(i, _)| i.clone()))
    };
    let may = writable
        || match &ino {
            Some(i) => may_see_cache(i),
            // inode のないもの (パイプの読むほう、/dev/null など)
            None => {
                let (st, c) = (f.borrow().stat(), cred::current());
                let m = vfs::Meta { mode: st.mode, uid: st.uid, gid: st.gid, ..vfs::Meta::default() };
                c.owns(&m) || c.check(&m, cred::W).is_ok()
            }
        };
    if !may {
        return Err(-cred::EPERM);
    }
    if flags != 0 {
        return Err(crate::why::inval());
    }
    let first = off >> 12;
    let last = if len == 0 { u64::MAX } else { off.wrapping_add(len).wrapping_sub(1) >> 12 };
    let mut sum = [0u64; vfs::CacheBits::KINDS];
    let mut at = (first <= last).then_some(first);
    while let (Some(i), Some(ino)) = (at, &ino) {
        at = crate::vm::cache_step(ino, first, last, i, &mut sum);
        proc::give_way();
        if proc::current().killed {
            return Err(-4); // EINTR
        }
    }
    let v: Vec<u8> = sum.iter().flat_map(|x| x.to_le_bytes()).collect();
    out(to, &v)?;
    Ok(0)
}

/// iovec を写す (Linux の iovec_from_user): 多すぎるか、長さが負なら EINVAL
pub fn iovec_from_user(iov: usize, cnt: usize) -> Result<Vec<(usize, usize)>, i64> {
    if cnt > 1024 {
        return Err(crate::why::inval());
    }
    let mut v = Vec::with_capacity(cnt);
    for i in 0..cnt {
        let mut b = [0u8; 16];
        proc::current().pt().copy_in(&mut b, iov.wrapping_add(i * 16)).ok_or(-EFAULT)?;
        let (base, len) = (u64::from_le_bytes(b[..8].try_into().unwrap()) as usize, u64::from_le_bytes(b[8..].try_into().unwrap()) as usize);
        if (len as i64) < 0 {
            return Err(crate::why::inval());
        }
        v.push((base, len));
    }
    Ok(v)
}

/// 自分の入れ物の iovec (Linux の __import_iovec): ユーザーの番地からはみ出せば EFAULT。みなで MAX_RW_COUNT まで (その先は切る)
pub fn iovecs(iov: usize, cnt: usize) -> Result<Vec<(usize, usize)>, i64> {
    let mut v = iovec_from_user(iov, cnt)?;
    let mut room = MAX_RW_COUNT;
    for (base, len) in v.iter_mut() {
        // 1 つだけなら、切ってから番地を見る (import_ubuf)
        if cnt == 1 {
            *len = (*len).min(room);
        }
        access_ok(*base, *len)?;
        *len = (*len).min(room);
        room -= *len;
    }
    Ok(v)
}

/// iovec の長さの和 (1 つが i64 をこえれば EINVAL: Linux の iovec_from_user)
pub fn iov_total(v: &[(usize, usize)]) -> Result<usize, i64> {
    let mut t: usize = 0;
    for &(_, l) in v {
        if l > i64::MAX as usize {
            return Err(crate::why::inval());
        }
        t = t.saturating_add(l);
    }
    Ok(t)
}

pub fn writev(fd: u64, iov: usize, cnt: usize) -> R {
    writev2(fd, iov, cnt, 0)
}

pub fn readv(fd: u64, iov: usize, cnt: usize) -> R {
    readv2(fd, iov, cnt, 0)
}

/// readv (preadv2 の off が -1 のときも): Linux の do_readv → vfs_readv の順 (EBADF、read のないものは EINVAL、iovec の
/// EINVAL / EFAULT、長さ 0 なら flags も見ずに 0、位置のしらべ、flags、読む)。入れ物ごとに読み、2 つめからは待たない
/// (パイプは 1 つめに入った分で)。しくじっても、それまでに読めた分があればそれ (さわれない入れ物の EFAULT など)。
/// read_iter のもの (eventfd、timerfd、signalfd: FileOps::rw_iter) は入れ物みなで 1 回読む
/// readv / preadv の知らせ: Linux の vfs_readv は 0 バイト (入れ物がみな 0 か、終わり) でも IN_ACCESS (read は 1 バイト
/// より多く読んだときだけ。読んだ分の知らせは read のほうで)
fn readv_notify(f: &FileRef, r: R) -> R {
    if r == Ok(0)
        && !f.borrow().nonotify
        && let Some((i, path)) = inode_path(f)
    {
        inotify::file_event(&path, &i, inotify::IN_ACCESS);
    }
    r
}

fn readv2(fd: u64, iov: usize, cnt: usize, flags: u32) -> R {
    let f = file_of(fd)?;
    let r = readv2_in(&f, fd, iov, cnt, flags);
    readv_notify(&f, r)
}

/// read だけのもの (FileOps::rw_iter が Some(false): inotify、fanotify、eventfd の書き) の readv / writev は、Linux の
/// do_loop_readv_writev のとおり長さ 0 の入れ物でも read / write を呼ぶ (inotify は EINVAL、eventfd は EINVAL)
fn loop_rw(f: &FileRef, write: bool) -> bool {
    f.borrow().kind.rw_iter(write) == Some(false)
}

fn readv2_in(f: &FileRef, fd: u64, iov: usize, cnt: usize, flags: u32) -> R {
    let f = f.clone();
    file::rw_mode(&f, false)?;
    let v = iovecs(iov, cnt)?;
    let total = iov_total(&v)?;
    if total == 0 {
        return Ok(0);
    }
    verify_area(&f, total, false)?;
    rwf_check(&f, flags, false)?;
    // AF_UNIX のソケットは、入れ物みなで 1 回受ける (dgram の 1 つのメッセージ)
    if let Some(r) = ops_of(&f).and_then(|o| o.readv(&f, &v, flags & RWF_NOWAIT != 0)) {
        return r;
    }
    if f.borrow().kind.rw_iter(false) == Some(true) {
        return read_gather(&f, &v, total.min(CHUNK), flags & RWF_NOWAIT != 0);
    }
    if let Some(packets) = pipe_packets(&f) {
        return readv_pipe(&f, &v, total, flags & RWF_NOWAIT != 0, packets);
    }
    let lp = loop_rw(&f, false);
    let mut done: usize = 0;
    for (base, len) in v {
        if len == 0 && !lp {
            continue;
        }
        match read_flags(fd, base, len, flags, done > 0, total - done) {
            Ok(n) => {
                done += n as usize;
                if (n as usize) < len {
                    break;
                }
            }
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        }
    }
    Ok(done as i64)
}

/// writev (pwritev2 の off が -1 のときも): RWF_APPEND なら終わりに、RWF_NOAPPEND なら O_APPEND でも位置に。
/// aios がえらんだちがい (pipe-fault): 途中の入れ物にさわれなければ、そこまでの分をみな書いてその数を返す (なにも
/// 書けなければ EFAULT)。Linux のパイプは 4 KiB のページごとに写し、足りないページは捨てる (7 バイトなら EFAULT、
/// 12000 バイトなら 4096)。readv も同じ。doc/linux.md の「aios がえらんだちがい」
fn writev2(fd: u64, iov: usize, cnt: usize, flags: u32) -> R {
    let f = file_of(fd)?;
    file::rw_mode(&f, true)?;
    let v = iovecs(iov, cnt)?;
    let total = iov_total(&v)?;
    if total == 0 {
        return Ok(0);
    }
    verify_area(&f, total, true)?;
    rwf_check(&f, flags, true)?;
    if flags & RWF_ATOMIC != 0 {
        let pos = f.borrow().offset;
        let (n, at) = atomic_write(&f, &v, total, pos as u64, flags, false)?;
        f.borrow_mut().offset = at as usize + n;
        write_sync(&f, flags, n)?;
        return Ok(n as i64);
    }
    // AF_UNIX のソケットは、入れ物みなを 1 回で送る (dgram の 1 つのメッセージ)
    if let Some(r) = ops_of(&f).and_then(|o| o.writev(&f, &v, flags & RWF_NOWAIT != 0, flags & RWF_NOSIGNAL != 0)) {
        return r;
    }
    let append = if flags & RWF_APPEND != 0 {
        Some(true)
    } else if flags & RWF_NOAPPEND != 0 {
        Some(false)
    } else {
        None
    };
    if gathers(&f) {
        return Ok(file::write_opt2(&f, &gather(&v, total)?, flags & RWF_NOWAIT != 0, append)? as i64);
    }
    if matches!(f.borrow().kind, Kind::PipeWrite(_) | Kind::PipeRw(_)) {
        return writev_pipe(&f, &v, total, flags);
    }
    let lp = loop_rw(&f, true);
    let done = write_wrapped(flags, || {
        let mut done: usize = 0;
        for (base, len) in v {
            if len == 0 && !lp {
                continue;
            }
            match write_flags(fd, base, len, flags | SYNC_LATER, append) {
                Ok(n) => {
                    done += n as usize;
                    if (n as usize) < len {
                        break;
                    }
                }
                Err(e) if done == 0 => return Err(e),
                Err(_) => break,
            }
        }
        Ok(done)
    })?;
    write_sync(&f, flags, done)?;
    Ok(done as i64)
}

/// パイプの writev: 入れ物みなを続けて 1 回の write で (Linux の pipe_write。PIPE_BUF までは分かれず、ほかの書き手の
/// ものがあいだに入らない。前は入れ物ごとに書いていた。小包なら 1 つになる)。64 KiB ずつ、さわれるところまで
fn writev_pipe(f: &FileRef, v: &[(usize, usize)], total: usize, flags: u32) -> R {
    if pipe_dead(f) {
        return Err(broken_pipe(flags));
    }
    let mut left = v.iter().copied();
    let mut cur = (0usize, 0usize);
    let mut done = 0;
    let mut cut = false;
    while done < total && !cut {
        let mut tmp = uninit((total - done).min(CHUNK))?;
        let mut at = 0;
        while at < tmp.len() && !cut {
            if cur.1 == 0 {
                match left.next() {
                    Some(c) => cur = c,
                    None => break,
                }
                continue;
            }
            let k = cur.1.min(tmp.len() - at);
            let got = in_some(&mut tmp[at..at + k], cur.0);
            at += got;
            cur = (cur.0.wrapping_add(got), cur.1 - got);
            cut = got < k;
        }
        tmp.truncate(at);
        if at == 0 {
            break;
        }
        match file::write_opt2(f, &tmp, flags & RWF_NOWAIT != 0, None) {
            Ok(n) => {
                done += n;
                if n < at {
                    break;
                }
            }
            Err(e) => {
                if done == 0 {
                    return Err(if e == -file::EPIPE { broken_pipe(flags) } else { e });
                }
                break;
            }
        }
    }
    if done == 0 {
        return Err(-EFAULT);
    }
    if done < total && pipe_dead(f) {
        broken_pipe(flags);
    }
    Ok(done as i64)
}

/// 読み手のいないパイプか
fn pipe_dead(f: &FileRef) -> bool {
    match &f.borrow().kind {
        Kind::PipeWrite(p) | Kind::PipeRw(p) => p.borrow().readers() == 0,
        _ => false,
    }
}

/// 読み手のいないパイプに書いた: SIGPIPE (既定なら EL0 へ戻るときに終わる。RWF_NOSIGNAL なら送らない) と EPIPE
fn broken_pipe(flags: u32) -> i64 {
    if flags & RWF_NOSIGNAL == 0 {
        crate::signal::send_thread(proc::current(), crate::signal::SIGPIPE, crate::signal::SigInfo::from(crate::signal::SI_KERNEL));
    }
    -file::EPIPE
}

/// writev の入れ物みなで 1 回書くもの (Inode::gathers) か
fn gathers(f: &FileRef) -> bool {
    matches!(&f.borrow().kind, Kind::Inode(i, _) if i.gathers())
}

/// 入れ物みなを 1 つに写す (Linux の copy_from_iter_full: どれかにさわれなければ EFAULT で、何も書かない)
fn gather(v: &[(usize, usize)], total: usize) -> Result<Vec<u8>, i64> {
    if total > WHOLE_MAX {
        return Err(-ENOMEM);
    }
    let mut tmp = uninit(total)?;
    let mut at = 0;
    for &(base, len) in v {
        proc::current().pt().copy_in(&mut tmp[at..at + len], base).ok_or(-EFAULT)?;
        at += len;
    }
    Ok(tmp)
}

/// パイプの readv: 入れ物みなで 1 回読む (小包は入れ物に分けて渡る)。取り出したものは戻せないので、中身があるなら
/// 入れ物にさわれるかを先に (さわれるところまで。小包は、みなさわれなければ EFAULT: read_flags と同じ)
fn readv_pipe(f: &FileRef, v: &[(usize, usize)], total: usize, nowait: bool, packets: bool) -> R {
    let mut max = total.min(CHUNK);
    if let Some(have) = stream_has_data(f) {
        max = total.min(have).min(1 << 20);
        let pt = proc::current().pt();
        let mut room = 0;
        for &(base, len) in v {
            let k = len.min(max - room);
            let got = pt.reachable(base, k, true);
            room += got;
            if got < k {
                break;
            }
        }
        if room == 0 || (packets && room < max) {
            return Err(-EFAULT);
        }
        max = room;
    }
    read_gather(f, v, max, nowait)
}

/// read_iter のもの (FileOps::rw_iter) の readv: 入れ物みなの長さ (max まで) で 1 回読み、入れ物に分けて写す
/// (Linux の copy_to_iter。eventfd の 8 バイトが 5 と 5 の入れ物にまたがっても読める)
fn read_gather(f: &FileRef, v: &[(usize, usize)], max: usize, nowait: bool) -> R {
    let mut tmp = crate::heap::try_vec(max, true)?;
    let n = file::read_opt(f, &mut tmp, nowait)?;
    let mut done = 0;
    for &(base, len) in v {
        if done >= n {
            break;
        }
        let k = len.min(n - done);
        if let Err(e) = out(base, &tmp[done..done + k]) {
            return if done == 0 { Err(e) } else { Ok(done as i64) };
        }
        done += k;
    }
    Ok(done as i64)
}

/// preadv2: off が -1 なら、いまの位置で readv。ほかは preadv と同じ
pub fn preadv2(fd: u64, iov: usize, cnt: usize, off: i64, flags: u32) -> R {
    if off == -1 {
        return readv2(fd, iov, cnt, flags);
    }
    preadv(fd, iov, cnt, off, flags)
}

/// preadv: off から順に、iovec ごとに pread (Linux の do_preadv。たしかめる順は positional。-1 も負の off で EINVAL:
/// いまの位置になるのは preadv2 だけ。前は preadv も -1 をいまの位置にしていた)
pub fn preadv(fd: u64, iov: usize, cnt: usize, off: i64, flags: u32) -> R {
    let f = positional(fd, off, false)?;
    let r = preadv_in(&f, fd, iov, cnt, off, flags);
    readv_notify(&f, r)
}

fn preadv_in(f: &FileRef, fd: u64, iov: usize, cnt: usize, off: i64, flags: u32) -> R {
    let f = f.clone();
    let v = iovecs(iov, cnt)?;
    let total = iov_total(&v)?;
    if total == 0 {
        return Ok(0);
    }
    verify_pos(off, total)?;
    file::rw_perm(&f, false, off as u64, total)?;
    rwf_check(&f, flags, false)?;
    let mut done: usize = 0;
    for (base, len) in v {
        if len == 0 {
            continue;
        }
        match pread_flags(fd, base, len, off + done as i64, flags, total - done) {
            Ok(n) => {
                done += n as usize;
                if (n as usize) < len {
                    break;
                }
            }
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        }
    }
    Ok(done as i64)
}

/// RWF_ATOMIC の書きこみ (rwf_check がうけつけた、ちぎれずに書けるものだけ)。答えは (書いた数, 書いた位置)。
/// ブロック装置は FileOps::write_atomic が Linux の blkdev_write_iter の順にたしかめてから、入れ物を 1 つのバッファに
/// 写させて 1 つの要求で書く (RWF_APPEND は見ない: blkdev_write_iter も generic_write_checks を通らない)。ふつうの
/// ファイル (ext4) は Inode::write_atomic で、RWF_APPEND か、位置を持つ書きこみ (positional でない) の O_APPEND
/// (RWF_NOAPPEND がなければ) なら終わりに (generic_write_checks_count の IOCB_APPEND。pwrite の O_APPEND は
/// aios がえらんだちがい pwrite-append のとおり off に)。書けたら IN_MODIFY
fn atomic_write(f: &FileRef, v: &[(usize, usize)], total: usize, pos: u64, flags: u32, positional: bool) -> Result<(usize, u64), i64> {
    const EOPNOTSUPP: i64 = 95;
    let (direct, o_append) = {
        let b = f.borrow();
        (b.flags & crate::arch::abi::O_DIRECT != 0, b.flags & file::O_APPEND != 0)
    };
    let addr = v.first().map_or(0, |s| s.0);
    let mut fill = |buf: &mut [u8]| {
        let mut at = 0;
        for &(base, len) in v {
            proc::current().pt().copy_in(&mut buf[at..at + len], base).ok_or(-EFAULT)?;
            at += len;
        }
        Ok(())
    };
    if let Some((i, _)) = inode_path(f) {
        let append = flags & RWF_APPEND != 0 || (!positional && o_append && flags & RWF_NOAPPEND == 0);
        let r = i.write_atomic(pos, v.len(), addr, total, direct, append, &|| vfs::drop_privs(&i), &mut fill)?;
        if !f.borrow().nonotify
            && let Kind::Inode(_, path) = &f.borrow().kind
        {
            inotify::file_event(&path.here(), &i, inotify::IN_MODIFY);
        }
        return Ok(r);
    }
    let Some(o) = ops_of(f) else { return Err(-EOPNOTSUPP) };
    o.write_atomic(pos, v.len(), addr, total, direct, flags & RWF_NOWAIT != 0, &mut fill).map(|n| (n, pos))
}

/// pwritev2: off が -1 なら、いまの位置で writev。ほかは pwritev と同じ
pub fn pwritev2(fd: u64, iov: usize, cnt: usize, off: i64, flags: u32) -> R {
    if off == -1 {
        return writev2(fd, iov, cnt, flags);
    }
    pwritev(fd, iov, cnt, off, flags)
}

/// pwritev: off から順に、iovec ごとに pwrite (-1 も EINVAL。いまの位置になるのは pwritev2 だけ)。RWF_APPEND なら off は
/// 見ずに終わりに (Linux の generic_write_checks)。O_APPEND の fd でも off に書くのは pwrite と同じ (aios がえらんだ
/// ちがい pwrite-append。Linux は RWF_NOAPPEND のときだけ)
pub fn pwritev(fd: u64, iov: usize, cnt: usize, off: i64, flags: u32) -> R {
    let f = positional(fd, off, true)?;
    let v = iovecs(iov, cnt)?;
    let total = iov_total(&v)?;
    if total == 0 {
        return Ok(0);
    }
    verify_pos(off, total)?;
    file::rw_perm(&f, true, off as u64, total)?;
    rwf_check(&f, flags, true)?;
    if flags & RWF_ATOMIC != 0 {
        let (n, _) = atomic_write(&f, &v, total, off as u64, flags, true)?;
        write_sync(&f, flags, n)?;
        return Ok(n as i64);
    }
    if gathers(&f)
        && let Some((i, path)) = inode_path(&f)
    {
        let n = i.write_at(off as usize, &gather(&v, total)?)?;
        if !f.borrow().nonotify {
            inotify::file_event(&path, &i, inotify::IN_MODIFY);
        }
        return Ok(n as i64);
    }
    let off = match inode_path(&f) {
        Some((i, _)) if flags & RWF_APPEND != 0 => i.meta().size as i64,
        _ => off,
    };
    let done = write_wrapped(flags, || {
        let mut done: usize = 0;
        for (base, len) in v {
            if len == 0 {
                continue;
            }
            match pwrite_flags(fd, base, len, off + done as i64, flags | SYNC_LATER) {
                Ok(n) => {
                    done += n as usize;
                    if (n as usize) < len {
                        break;
                    }
                }
                Err(e) if done == 0 => return Err(e),
                Err(_) => break,
            }
        }
        Ok(done)
    })?;
    write_sync(&f, flags, done)?;
    Ok(done as i64)
}

/// posix_fadvise (fadvise64): DONTNEED はページキャッシュと ext4 のブロックのキャッシュから、だれも写していない・まだ
/// 書いていないものを外す (そのあとの RWF_NOWAIT は EAGAIN)。NORMAL、RANDOM、SEQUENTIAL は開いた口に覚える (OpenFile::advice)。
/// WILLNEED は読んでおく。先読みを自分でするもの (FUSE) には知らせをみな伝える
/// (Inode::fadvise)。パイプには ESPIPE、知らない advice と負の off / len は EINVAL
pub fn fadvise(fd: u64, off: i64, len: i64, advice: u64) -> R {
    const POSIX_FADV_DONTNEED: u64 = 4;
    let f = file_of(fd)?;
    if matches!(f.borrow().kind, Kind::PipeRead(_) | Kind::PipeWrite(_) | Kind::PipeRw(_)) {
        return Err(-file::ESPIPE);
    }
    if off < 0 || len < 0 || advice > 5 {
        return Err(crate::why::inval());
    }
    if let Some((i, _)) = inode_path(&f) {
        if advice == POSIX_FADV_DONTNEED {
            crate::vm::uncache(&i, off as usize, len as usize);
            i.uncache(off as u64, len as u64);
        }
        if advice <= 2 {
            f.borrow_mut().advice = advice as u8;
        }
        i.fadvise(advice, off as u64, len as u64);
    }
    Ok(0)
}

/// readahead(2): fd の off から count バイトを先読み (Linux の ksys_readahead: 読める口でなければ EBADF、ふつうの
/// ファイルでなければ EINVAL、あとは fadvise の WILLNEED)
pub fn readahead(fd: u64, off: i64, count: usize) -> R {
    const POSIX_FADV_WILLNEED: u64 = 3;
    let f = file_of(fd)?;
    let acc = f.borrow().flags & file::O_ACCMODE;
    if f.borrow().flags & file::O_PATH != 0 || acc == file::O_WRONLY {
        return Err(-EBADF);
    }
    let Some((i, _)) = inode_path(&f) else { return Err(crate::why::inval()) };
    if i.meta().mode & vfs::S_IFMT != vfs::S_IFREG || (count as i64) < 0 {
        return Err(crate::why::inval());
    }
    i.fadvise(POSIX_FADV_WILLNEED, off as u64, count as u64);
    Ok(0)
}

/// openat のフラグ (Linux の build_open_how): 知らないものは捨て (openat2 は EINVAL)、O_PATH なら、いっしょに使えるもの
/// だけ残す。あとは openat2 と同じに確かめる
fn open_flags(flags: u64) -> Result<u64, i64> {
    let flags = flags & VALID_OPEN_FLAGS;
    check_open_flags(if flags & O_PATH != 0 { flags & O_PATH_FLAGS } else { flags })
}

/// open のフラグの組み合わせ (Linux の build_open_flags)。O_CREAT | O_DIRECTORY は、ディレクトリを作ってそのまま開く
/// (Linux 7.5 から。mkdir と open のあいだに、ほかの人のものとすりかわらない): O_EXCL とともに、書く口でも O_TRUNC でも
/// なく (O_TMPFILE は O_DIRECTORY をふくむので O_CREAT とは使えない)。O_TMPFILE は O_DIRECTORY とともに、書く口で。
/// パスも dirfd も見る前に確かめる (EINVAL が先)
fn check_open_flags(flags: u64) -> Result<u64, i64> {
    let read_only = flags as u32 & file::O_ACCMODE == file::O_RDONLY && flags & O_TRUNC == 0;
    if is_mkdir(flags) && (flags & O_EXCL == 0 || flags & O_TMPFILE != 0 || !read_only) {
        return Err(crate::why::inval());
    }
    if flags & O_TMPFILE != 0 && (flags & O_DIRECTORY == 0 || flags as u32 & file::O_ACCMODE == file::O_RDONLY) {
        return Err(crate::why::inval());
    }
    // ふつうのファイルとディレクトリを、いっしょには求められない
    if flags & (O_DIRECTORY | OPENAT2_REGULAR) == O_DIRECTORY | OPENAT2_REGULAR {
        return Err(crate::why::inval());
    }
    Ok(flags)
}

/// ディレクトリを作って開く open か (Linux の O_IS_MKDIR)
fn is_mkdir(flags: u64) -> bool {
    flags & (O_CREAT | O_DIRECTORY) == O_CREAT | O_DIRECTORY
}

pub fn openat(dirfd: i64, pathp: usize, flags: u64, mode: u64) -> R {
    open_async(open_flags(flags).and_then(|f| open_path(dirfd, pathp, f, mode)))
}

/// open の O_ASYNC: F_SETFL で立てたのと同じく、fasync のあるもの (FIFO、端末 ...) の知らせの表に入れる (fasync::toggle。
/// ないものは印だけ)。aios がえらんだちがい (open-async): Linux は open の O_ASYNC を f_flags に置くだけで f_op->fasync を
/// 呼ばないので、F_GETFL には見えるが知らせは来ず、F_SETFL で立てても変わらない (外して立てなおすしかない: open(2) の BUGS)
fn open_async(r: R) -> R {
    if let Ok(fd) = r
        && let Some(f) = proc::current().files().get(fd as u64).cloned()
        && f.borrow().flags & crate::fasync::FASYNC != 0
    {
        crate::fasync::toggle(fd as i32, &f, true);
    }
    r
}

/// O_EMPTYPATH で名前が空のもの (Linux の LOOKUP_EMPTY の path_init): dirfd のファイルそのもの (AT_FDCWD はいまの
/// ディレクトリ) を開きなおす。/proc/self/fd/N を開くのと同じで、/proc がなくてもできる
fn open_empty(dirfd: i64, flags: u64, mode: u64) -> R {
    let (ino, at) = if dirfd == AT_FDCWD {
        let (ino, full) = start_dir(dirfd)?;
        (ino, Spot::new(full))
    } else {
        let f = file_of(dirfd as u64)?;
        let node = f.borrow().node().map(|(i, p)| (i.clone(), p.clone()));
        match node {
            Some(n) => n,
            None => return open_same(f, flags),
        }
    };
    if flags & O_TMPFILE != 0 {
        return open_tmpfile(at.here().into_owned(), ino, flags, mode);
    }
    open_found(Ok((at, ino)), flags, mode)
}

/// 名前のないもの (パイプ、ソケット、端末、eventfd ...) を開きなおす: そのもの [quirk tty-root-fdlink]
fn open_same(f: FileRef, flags: u64) -> R {
    if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
        return Err(-EEXIST);
    }
    if flags & OPENAT2_REGULAR != 0 {
        return Err(-EFTYPE);
    }
    if flags & O_DIRECTORY != 0 {
        return Err(-ENOTDIR);
    }
    // ソケットは開けない (sock_no_open)。名前のない inode (eventfd、epoll、pidfd など) は root のもので、ほかの人には
    // 許しがなく (EACCES)、root も開けない
    if flags & O_PATH == 0 {
        match f.borrow().stat().mode & S_IFMT {
            vfs::S_IFSOCK => return Err(-ENXIO),
            0 => return Err(if crate::cred::current().capable(crate::cred::CAP_DAC_OVERRIDE) { -ENXIO } else { -EACCES }),
            _ => {}
        }
    }
    let fd = proc::current().files().add(f, flags & O_CLOEXEC != 0, 0)?;
    Ok(fd as i64)
}

/// flags は open_flags か check_open_flags を通したもの
fn open_path(dirfd: i64, pathp: usize, flags: u64, mode: u64) -> R {
    let path = user_str(pathp)?;
    proc::current().files().spare()?;
    if path.is_empty() {
        return if flags & O_EMPTYPATH != 0 { open_empty(dirfd, flags, mode) } else { Err(-ENOENT) };
    }
    // 開いているディレクトリからはそこから (ルートからたどりなおさない: 上のディレクトリが通れなくなっても、
    // 名前が変わっても。Linux と同じ)
    let start = base_ino(dirfd, &path)?;
    let cwd = proc::current().files().cwd();
    let lookup = |follow: bool| match &start {
        Some((dir, dir_path)) => vfs::lookup_at(dir, dir_path, &path, follow),
        None => vfs::lookup(&cwd, &path, follow),
    };
    // O_CREAT と O_EXCL なら、最後のリンクはたどらない (リンクがあれば EEXIST。Linux と同じ)
    let follow = flags & O_NOFOLLOW == 0 && flags & (O_CREAT | O_EXCL) != O_CREAT | O_EXCL;
    if follow && let Some(f) = fd_link(dirfd, &path) {
        return open_same(f, flags);
    }
    // O_CREAT: 親までたどってから (そこまでのしくじりが先)、. .. / はもうあるディレクトリ (O_EXCL なら EEXIST、
    // でなければ EISDIR。あとに / があっても)、name/ は作らない (あってもなくても EISDIR。ディレクトリを作るならよい)。
    // Linux の open_last_lookups (. と .. を先に見る) と do_open
    // そのあと最後の名前を 1 つずつ (リンクの中身の最後の名前も)。なければ作り、リンクの中身が name/ なら EISDIR
    // (O_CREAT と O_TMPFILE はいっしょに使えない: open_flags)
    if flags & O_CREAT != 0 {
        let p = vfs::parent_last(start, &cwd, &path)?;
        p.alive()?;
        if is_mkdir(flags) && p.dir.no_atomic_mkdir() {
            return Err(-vfs::EOPNOTSUPP);
        }
        if p.last != vfs::Last::Norm {
            return Err(if flags & O_EXCL != 0 { -EEXIST } else { -EISDIR });
        }
        if p.slash && !is_mkdir(flags) {
            return Err(-EISDIR);
        }
        learn_parent(&p);
        return open_found(create_target(p, follow, flags)?, flags, mode);
    }
    // O_TMPFILE: そのディレクトリに名前のないファイル
    if flags & O_TMPFILE != 0 {
        let (full, dir) = lookup(flags & O_NOFOLLOW == 0)?;
        return open_tmpfile(full, dir, flags, mode);
    }
    // 大きなロックなしの open (file::fast_open) が引けるように、読むだけで開くものの答えを statc に覚えさせる
    // (newfstatat と同じく、開いているディレクトリからのものは覚えない。「ない」も)。O_DIRECTORY (opendir) のものも:
    // その中のファイルを、はじめて開くときに大きなロックなしで引ける (statc::learn_lookup は親のディレクトリが表にいる。
    // rg や find はディレクトリを opendir して、その中を開く)
    let learn = flags & !(SIMPLE_OPEN | O_DIRECTORY) == 0 && (dirfd == AT_FDCWD || path.starts_with('/'));
    let (full, ino) = match lookup(follow) {
        Err(e) if e == -ENOENT && learn => {
            crate::statc::learn_missing(&path, true);
            return Err(e);
        }
        r => r?,
    };
    let at = Spot::new(full);
    // 大きなロックなしの open が、いまの答えを表で確かめてから来たもの (棚になかった) は、覚えなおさない。新しく開くには
    // 親のディレクトリも表にいる (fastdir::fast_open) ので、なければそれを
    if learn && ino.fast_stat() {
        if !crate::statc::seen_take(proc::current().pid, pathp) {
            crate::statc::learn(&path, true, &ino, mgtime(&ino));
        } else if crate::statc::dir_of(proc::current(), dir_of(&at.here()).as_bytes()).is_none()
            && let Ok((full, dir)) = vfs::lookup("", dir_of(&at.here()), true)
        {
            crate::statc::learn_dir(&alloc::format!("/{}", full), &dir, mgtime(&dir));
        }
    }
    open_found(Ok((at, ino)), flags, mode)
}

/// 大きなロックなしの open が開けるフラグ (O_RDONLY と、O_LARGEFILE、O_CLOEXEC、O_NOCTTY): file::fast_open
const SIMPLE_OPEN: u64 = crate::arch::abi::O_LARGEFILE as u64 | O_CLOEXEC | 0o400;

/// O_CREAT で開くもの: あるもの (パス, inode) か、作るところ (親, 名前, パス)。Linux の open_last_lookups と同じく、
/// 最後の名前がリンクなら (follow のとき) その中身をリンクのあるディレクトリからたどり、中身の最後の名前で
/// また同じことを (合わせて 40 まで)。中身の終わりが / なら引く前に EISDIR、. や .. ならディレクトリ (EISDIR)。
/// 指す先のないリンクなら、その指す先に作る。O_EXCL なら最後の名前は覚えていても聞きなおす (Linux の LOOKUP_EXCL:
/// Inode::lookup_fresh)
type Found = Result<(Spot, InodeRef), (InodeRef, String, String)>;

fn create_target(mut p: vfs::Parent, follow: bool, flags: u64) -> Result<Found, i64> {
    let (excl, mkdir) = (flags & O_EXCL != 0, is_mkdir(flags));
    for _ in 0..40 {
        if p.last != vfs::Last::Norm {
            return Err(-EISDIR);
        }
        // name/ には作れない (あってもなくても EISDIR): たどったリンクの中身の終わりの / も (Linux の
        // open_last_lookups は、引く前に nd->last のあとの / を見る)。ディレクトリなら作れる
        if p.slash && !mkdir {
            return Err(-EISDIR);
        }
        p.alive()?;
        p.name_ok()?;
        p.dir.ready(vfs::Soon::Create(&p.name, mkdir));
        // あるものは、かぶせてあればその上のもの (ファイルの bind マウント: /etc/hosts などを O_CREAT で開いても下に書かない)
        let link = match if excl { p.dir.lookup_fresh(&p.name) } else { p.dir.lookup(&p.name) }.map(|i| vfs::cross_by(&p.home(), &p.name, i)) {
            Ok((_, c)) if follow && c.meta().mode & S_IFMT == vfs::S_IFLNK => {
                vfs::may_follow_link(&p.dir.meta(), &c.meta())?;
                c.readlink()?
            }
            Ok((full, c)) => {
                let at = Spot::new(full);
                if !excl {
                    vfs::may_create_in_sticky(&p.dir.meta(), &c.meta())?;
                }
                return Ok(Ok((at, c)));
            }
            Err(e) if e == -ENOENT => {
                p.dir.no_new()?;
                let full = p.full();
                return Ok(Err((p.dir, p.name, full)));
            }
            Err(e) => return Err(e),
        };
        if link.is_empty() {
            return Err(-ENOENT);
        }
        p = vfs::parent_last(Some((p.dir.clone(), p.home())), "", &link)?;
        if p.slash {
            return Err(-EISDIR);
        }
    }
    Err(-vfs::ELOOP)
}

/// O_TMPFILE で開く (Linux の do_tmpfile と vfs_tmpfile): dir はディレクトリで、書けて通れること。
/// mode は umask をかけて (作ったばかりなので mode に関係なく開ける)。O_EXCL がなければ、あとで linkat
/// (AT_EMPTY_PATH か /proc/self/fd/N) で名前をつけられる
fn open_tmpfile(full: String, dir: InodeRef, flags: u64, mode: u64) -> R {
    let at = Spot::new(full);
    if !dir.meta().is_dir() {
        return Err(-ENOTDIR);
    }
    let full = at.here();
    vfs::check_writable(&full)?;
    let c = cred::current();
    parent_writable(&c, &dir)?;
    // 変えられないディレクトリ (chattr +i) では、できるかを見る前に (vfs_tmpfile の inode_permission)
    if dir.immutable() {
        return Err(-cred::EPERM);
    }
    // LSM (砂場): そのディレクトリの下にふつうのファイルを作り、読み書きする。開いたファイルに覚えるもの (lsm_deny) も
    let lsm_deny = crate::security::file_open(&crate::security::FileOpen { path: &full, flags: flags as u32, dir: true, ouid: 0, how: crate::security::How::Tmpfile, dev: false })?;
    let ino = dir.tmpfile(mode as u32 & 0o7777 & !umask(), flags & O_EXCL == 0)?;
    own_new(&c, &dir, &ino)?;
    let own = at.child(&alloc::format!("#{} (deleted)", ino.meta().ino));
    let name = own.here().into_owned();
    // 開く許し (Linux の vfs_tmpfile → finish_open の do_dentry_open: fsnotify_open_perm。だめなら作ったものは捨てて、
    // 閉じる知らせもない)、開けたら OPEN (fsnotify_open: 名前は "#番号" で、入っているディレクトリの子として)
    inotify::perm(&name, &ino, inotify::FS_OPEN_PERM)?;
    let f = file::new(Kind::Inode(ino.clone(), own), file_flags(flags));
    f.borrow_mut().lsm_deny = lsm_deny;
    inotify::file_event(&name, &ino, inotify::IN_OPEN);
    let fd = proc::current().files().add(f, flags & O_CLOEXEC != 0, 0)?;
    Ok(fd as i64)
}

/// open のフラグ (O_ACCMODE と O_CREAT から __O_TMPFILE までと、O_EMPTYPATH)。知らないものは、openat2 では EINVAL
/// (openat は捨てる)
const VALID_OPEN_FLAGS: u64 = 0o37777703 | O_EMPTYPATH;
const O_PATH: u64 = 0o10000000;
const O_TMPFILE: u64 = 0o20000000;
/// 名前が空なら dirfd のファイルそのものを開きなおす (Linux 7.4 から)
const O_EMPTYPATH: u64 = 1 << 26;
/// O_PATH といっしょに使えるもの
const O_PATH_FLAGS: u64 = O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC | O_EMPTYPATH;
/// openat2 だけのもの (int に入らない上の 32 ビット。Linux 7.4 から): ふつうのファイルでなければ開かない (EFTYPE)
const OPENAT2_REGULAR: u64 = 1 << 32;
const EFTYPE: i64 = 134;

/// openat2(dirfd, path, how, size): struct open_how { u64 flags; u64 mode; u64 resolve; } (版 0 は 24 バイト。後ろに増えた
/// ところは 0 でなければ E2BIG)。openat とちがい、知らない flags、O_CREAT (か O_TMPFILE) なしの mode、O_PATH と
/// いっしょに使えない flags は EINVAL。resolve (RESOLVE_*) があれば vfs::lookup_resolve でたどる (cap-std (uv など) は
/// RESOLVE_BENEATH で、ディレクトリの外に出ない open に使う)。RESOLVE_CACHED はいつも EAGAIN: 覚えだけで答えるとは
/// 約束しないので、呼んだほうが RESOLVE_CACHED なしでやりなおす (Linux でも覚えになければそう答える)
pub fn openat2(dirfd: i64, pathp: usize, howp: usize, size: usize) -> R {
    open_async(openat2_how(dirfd, pathp, howp, size))
}

fn openat2_how(dirfd: i64, pathp: usize, howp: usize, size: usize) -> R {
    const E2BIG: i64 = 7;
    const EAGAIN: i64 = 11;
    const ENAMETOOLONG: i64 = 36;
    const VER0: usize = 24;
    if size < VER0 {
        return Err(crate::why::inval());
    }
    if size > 4096 {
        return Err(-E2BIG);
    }
    let mut b = vec![0u8; size];
    proc::current().pt().copy_in(&mut b, howp).ok_or(-EFAULT)?;
    if b[VER0..].iter().any(|&x| x != 0) {
        return Err(-E2BIG);
    }
    let word = |i: usize| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
    let (flags, mode, resolve) = (word(0), word(1), word(2));
    if flags & !(VALID_OPEN_FLAGS | OPENAT2_REGULAR) != 0 || mode & !0o7777 != 0 || resolve & !vfs::RESOLVE_ALL != 0 {
        return Err(crate::why::inval());
    }
    if mode != 0 && flags & (O_CREAT | O_TMPFILE) == 0 {
        return Err(crate::why::inval());
    }
    if flags & O_PATH != 0 && flags & !O_PATH_FLAGS != 0 {
        return Err(crate::why::inval());
    }
    check_open_flags(flags)?;
    if resolve & vfs::RESOLVE_BENEATH != 0 && resolve & vfs::RESOLVE_IN_ROOT != 0 {
        return Err(crate::why::inval());
    }
    if resolve & vfs::RESOLVE_CACHED != 0 {
        return Err(-EAGAIN);
    }
    if resolve == 0 {
        return open_path(dirfd, pathp, flags, mode);
    }
    let path = user_str(pathp)?;
    proc::current().files().spare()?;
    if path.is_empty() {
        return if flags & O_EMPTYPATH != 0 { open_empty(dirfd, flags, mode) } else { Err(-ENOENT) };
    }
    // ディレクトリを作るなら、name/ は name と同じ
    let path = match path.trim_end_matches('/') {
        t if is_mkdir(flags) && !t.is_empty() => String::from(t),
        _ => path,
    };
    // 絶対パスでも dirfd は使う (IN_ROOT のルート)
    let start = start_dir(dirfd)?;
    // O_CREAT と O_EXCL なら、最後のリンクはたどらない (リンクがあれば EEXIST。Linux と同じ)
    let follow = flags & O_NOFOLLOW == 0 && !(flags & O_CREAT != 0 && flags & O_EXCL != 0);
    // O_CREAT で name/ は、親までたどって (RESOLVE_* もそこまでで)、そこを通れれば、最後の名前を見ずに EISDIR
    // (Linux の open_last_lookups)。. .. / は open_found で (O_EXCL なら EEXIST、でなければ EISDIR)
    if flags & O_CREAT != 0 && path.ends_with('/') {
        let trimmed = path.trim_end_matches('/');
        let (dpart, name) = match trimmed.rsplit_once('/') {
            Some(("", n)) => ("/", n),
            Some((d, n)) => (d, n),
            None => ("", trimmed),
        };
        if !trimmed.is_empty() && name != "." && name != ".." {
            let dir = if dpart.is_empty() {
                start.0.clone()
            } else {
                match vfs::lookup_resolve(start.clone(), dpart, true, resolve, false)? {
                    vfs::Resolved::Found(_, d) => d,
                    vfs::Resolved::Missing(..) => return Err(-ENOENT),
                }
            };
            if !dir.meta().is_dir() {
                return Err(-ENOTDIR);
            }
            cred::current().check(&dir.meta(), cred::X)?;
            return Err(-EISDIR);
        }
    }
    if flags & O_TMPFILE != 0 {
        return match vfs::lookup_resolve(start, &path, follow, resolve, false)? {
            vfs::Resolved::Found(full, dir) => open_tmpfile(full, dir, flags, mode),
            vfs::Resolved::Missing(..) => Err(-ENOENT),
        };
    }
    let creat = flags & O_CREAT != 0;
    let found = match vfs::lookup_resolve_excl(start, &path, follow, resolve, creat, creat && flags & O_EXCL != 0)? {
        vfs::Resolved::Found(_, ino) | vfs::Resolved::Missing(ino, ..) if is_mkdir(flags) && ino.no_atomic_mkdir() => {
            return Err(-vfs::EOPNOTSUPP);
        }
        vfs::Resolved::Found(full, ino) => Ok((Spot::new(full), ino)),
        vfs::Resolved::Missing(parent, dir, name) if flags & O_CREAT != 0 => {
            // name/ は作れない
            if path.ends_with('/') {
                return Err(-EISDIR);
            }
            if name.len() > 255 {
                return Err(-ENAMETOOLONG);
            }
            let full = if dir.is_empty() { name.clone() } else { alloc::format!("{}/{}", dir, name) };
            Err((parent, name, full))
        }
        vfs::Resolved::Missing(..) => return Err(-ENOENT),
    };
    open_found(found, flags, mode)
}

/// 開いたファイルに残すフラグ (F_GETFL で見えるもの): 開くときだけのもの (O_CREAT、O_EXCL、O_NOCTTY、O_TRUNC) と
/// fd のもの (O_CLOEXEC) は残さない (Linux の do_dentry_open)
pub(crate) fn file_flags(flags: u64) -> u32 {
    const O_NOCTTY: u64 = 0o400;
    (flags & !(O_CREAT | O_EXCL | O_NOCTTY | O_TRUNC | O_CLOEXEC)) as u32
}

/// dirfd のディレクトリ (inode, パス)。AT_FDCWD ならいまのディレクトリ
fn start_dir(dirfd: i64) -> Result<(InodeRef, String), i64> {
    if dirfd == AT_FDCWD {
        let cwd = proc::current().files().cwd();
        return Ok((vfs::cwd_inode(&cwd)?, cwd));
    }
    let f = file_of(dirfd as u64)?;
    file::refresh(&f);
    let f = f.borrow();
    match &f.kind {
        Kind::Inode(i, p) if i.meta().is_dir() => Ok((i.clone(), p.here().into_owned())),
        _ => Err(-ENOTDIR),
    }
}

/// O_CREAT でなかった名前に、ふつうのファイルを: 作ったものと、開いた口 (作って、そのまま開けるファイルシステムは 1 度に:
/// FUSE の CREATE)
fn make_file(parent: &InodeRef, name: &str, full: &str, flags: u64, mode: u64) -> Result<(InodeRef, Option<InodeRef>), i64> {
    vfs::check_writable(full)?;
    // Linux の may_o_create の順: LSM の作る (security_path_mknod: landlock の MAKE_REG、AppArmor の create)、それから
    // 親の許可 (DAC)
    crate::security::path_mknod(full, vfs::S_IFREG | (mode as u32 & 0o7777), 0)?;
    let c = cred::current();
    parent_writable(&c, parent)?;
    break_deleg(parent)?;
    let mode = mode as u32 & 0o7777 & !umask();
    let (ino, opened) = match parent.create_open(name, mode, flags as u32) {
        Some(r) => r.map(|(ino, h)| (ino, Some(h)))?,
        None => (parent.create(name, mode, NewNode::File)?, None),
    };
    own_new(&c, parent, &ino)?;
    vfs::remember_new(full, parent, name, &ino);
    inotify::entry(parent, name, &ino, inotify::IN_CREATE);
    Ok((ino, opened))
}

/// なかった名前に、ディレクトリを (mkdirat と、open の O_CREAT | O_DIRECTORY)
fn make_dir(parent: &InodeRef, name: &str, full: &str, mode: u64) -> Result<InodeRef, i64> {
    vfs::check_writable(full)?;
    crate::security::path_mkdir(full)?;
    let c = cred::current();
    parent_writable(&c, parent)?;
    break_deleg(parent)?;
    // setuid と setgid は落とす (Linux の vfs_mkdir は S_IRWXUGO と S_ISVTX だけ。setgid は親が setgid なら own_new が)
    let ino = parent.create(name, mode as u32 & 0o1777 & !umask(), NewNode::Dir)?;
    own_new(&c, parent, &ino)?;
    vfs::remember_new(full, parent, name, &ino);
    inotify::entry(parent, name, &ino, inotify::IN_CREATE | inotify::IN_ISDIR);
    Ok(ino)
}

/// openat と openat2 の残り: あったもの (パス, inode) を開くか、なかったもの (親, 名前, パス) を O_CREAT で作って開く
fn open_found(found: Found, flags: u64, mode: u64) -> R {
    let (at, ino) = match found {
        Ok(found) => {
            if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                return Err(-EEXIST);
            }
            // O_CREAT であるディレクトリを開くことはできない。O_DIRECTORY でディレクトリでないものは ENOTDIR
            // (どちらも許可を見る前: Linux の do_open)
            if flags & O_CREAT != 0 && found.1.meta().is_dir() {
                return Err(-EISDIR);
            }
            if flags & OPENAT2_REGULAR != 0 && found.1.meta().mode & S_IFMT != vfs::S_IFREG {
                return Err(-EFTYPE);
            }
            if flags & O_DIRECTORY != 0 && !found.1.meta().is_dir() {
                return Err(-ENOTDIR);
            }
            found
        }
        Err((parent, name, full)) => {
            let at = Spot::new(full.clone());
            let dir = is_mkdir(flags);
            let made = if dir { make_dir(&parent, &name, &full, mode).map(|i| (i, None)) } else { make_file(&parent, &name, &full, flags, mode) };
            let (ino, opened) = match made {
                // 引いてから作るまでに、大きなロックなしの道が作った: それを開く (Linux はディレクトリのロックの中で引いて作る)
                Err(e) if e == -EEXIST && flags & O_EXCL == 0 && parent.fast_stat() => return Err(-vfs::ERESTART),
                r => r?,
            };
            // 作ったばかりのものは mode に関係なく開ける (DAC)。LSM の開く (security_file_open: landlock の READ_FILE /
            // WRITE_FILE、AppArmor の open) は作ったあとに: だめなら作ったものは残る (Linux と同じ)。返すのは開いたファイルに
            // 覚えるもの (lsm_deny)
            let lsm_deny = crate::security::file_open(&crate::security::FileOpen { path: &full, flags: flags as u32, dir, ouid: ino.meta().uid, how: crate::security::How::Created, dev: false })?;
            // fanotify の開く許し (Linux の do_dentry_open の fsnotify_open_perm_and_set_mode: 作ったものも。だめでも作った
            // ものは残る)
            vfs::notify::perm(&full, &ino, vfs::notify::FS_OPEN_PERM)?;
            // ディレクトリは O_DIRECT で開けない (開くところで見るので、作ったものは残る)
            if dir && flags as u32 & crate::arch::abi::O_DIRECT != 0 {
                return Err(crate::why::inval());
            }
            // 開いた口ごとのもの (FUSE の OPEN。CREATE で開いたものはそれ)
            let ino = match opened {
                Some(h) => h,
                None => match ino.open_file(flags as u32) {
                    Some(r) => r?,
                    None => ino,
                },
            };
            inotify::file_event(&full, &ino, inotify::IN_OPEN);
            let f = file::new(Kind::Inode(ino, at), file_flags(flags));
            rw_hint_forget(&f.borrow());
            f.borrow_mut().lsm_deny = lsm_deny;
            f.borrow_mut().created = true;
            let fd = proc::current().files().add(f, flags & O_CLOEXEC != 0, 0)?;
            return Ok(fd as i64);
        }
    };
    // O_PATH: 場所だけ。開く許可はいらず (たどれればよい)、デバイスや FIFO を開かず、リンクも (O_NOFOLLOW なら)
    // そのまま
    if flags & O_PATH != 0 {
        if flags & O_DIRECTORY != 0 && !ino.meta().is_dir() {
            return Err(-ENOTDIR);
        }
        let f = file::new(Kind::Inode(ino, at), file_flags(flags));
        let fd = proc::current().files().add(f, flags & O_CLOEXEC != 0, 0)?;
        return Ok(fd as i64);
    }
    let accmode = flags as u32 & file::O_ACCMODE;
    // ディレクトリを書く口で (O_TRUNC も書くこと) 開くのは、許可を見る前に EISDIR (Linux の may_open)
    if ino.meta().is_dir() && (accmode != file::O_RDONLY || flags & O_TRUNC != 0) {
        return Err(-EISDIR);
    }
    // ふつうのファイルを書く口で (O_TRUNC も)。Linux の順: O_TRUNC なら許可を見る前に読むだけのマウントか (do_open の
    // mnt_want_write: EROFS)、許可 (may_open)、動かしているプログラムか (ETXTBSY) と読むだけのマウントか (EROFS:
    // do_dentry_open の file_get_write_access)、それから LSM (security_file_open)。デバイスや FIFO はかまわない
    let reg_write = ino.meta().mode & S_IFMT == vfs::S_IFREG && (accmode != file::O_RDONLY || flags & O_TRUNC != 0);
    if reg_write && flags & O_TRUNC != 0 {
        vfs::check_writable(&at.here())?;
    }
    let want = match accmode {
        file::O_RDONLY => PR,
        file::O_WRONLY => PW,
        _ => PR | PW,
    } | if flags & O_TRUNC != 0 { PW } else { 0 };
    // 変えられないもの (chattr +i、efivarfs) を書くために開くのは EPERM (Linux の inode_permission: 許可を見る前)。
    // 足すだけのもの (+a) は、書くなら O_APPEND で、O_TRUNC なしで (Linux の may_open: 許可のあと)
    let guard = if want & PW != 0 { proc::io_restart(|| ino.guard_flags()) } else { 0 };
    if guard & 0x10 != 0 {
        return Err(-vfs::EPERM);
    }
    vfs::may(&ino, &ino.meta(), cred::current(), want)?;
    if guard & 0x20 != 0 && (flags & file::O_APPEND as u64 == 0 || flags & O_TRUNC != 0) {
        return Err(-vfs::EPERM);
    }
    if reg_write {
        if proc::executing(ino.id()) {
            return Err(-ETXTBSY);
        }
        vfs::check_writable(&at.here())?;
    }
    // LSM (security_file_open): 開く口の許しをパスで (AppArmor、それから landlock: ディレクトリは READ_DIR、ほか (デバイスも)
    // は READ_FILE / WRITE_FILE、O_TRUNC は TRUNCATE)。あとで使う TRUNCATE と (デバイスなら) IOCTL_DEV の許しを、開いた
    // ファイルに覚える (lsm_deny: Linux の hook_file_open)
    let full = at.here();
    // nodev のマウントと、特権のない人が作ったファイルシステムのデバイスは開けない (Linux の may_open の may_open_dev: EACCES)
    if matches!(ino.meta().mode & S_IFMT, vfs::S_IFCHR | vfs::S_IFBLK) && !vfs::may_open_dev(&full, &ino) {
        return Err(-cred::EACCES);
    }
    let lsm_deny = {
        let m = ino.meta();
        let dev = matches!(m.mode & S_IFMT, vfs::S_IFCHR | vfs::S_IFBLK);
        crate::security::file_open(&crate::security::FileOpen { path: &full, flags: flags as u32, dir: m.is_dir(), ouid: m.uid, how: crate::security::How::Open, dev })?
    };
    // fanotify の開く許し (Linux の do_dentry_open の fsnotify_open_perm_and_set_mode: LSM のあと、リースをこわす前、
    // 装置や FIFO を開く前、O_TRUNC で切りつめる前)
    vfs::notify::perm(&full, &ino, vfs::notify::FS_OPEN_PERM)?;
    // fd に置くまで、書く口・読む口があるものとして数える (リース: file::Opening)
    let _opening = (ino.meta().mode & S_IFMT == vfs::S_IFREG).then(|| file::Opening::new(ino.id(), accmode != file::O_RDONLY));
    // O_DIRECT で開けるのは、ふつうのファイルとディスクだけ (Linux の do_dentry_open: 開いたあと、切りつめる前に EINVAL)
    let direct = flags as u32 & crate::arch::abi::O_DIRECT != 0;
    let kind = match ino.meta().mode & S_IFMT {
        // ディレクトリは読むだけ (O_TRUNC も書くことになる: Linux の may_open)
        vfs::S_IFDIR => {
            if accmode != file::O_RDONLY || flags & O_TRUNC != 0 {
                return Err(-EISDIR);
            }
            if direct {
                return Err(crate::why::inval());
            }
            None
        }
        _ if flags & O_DIRECTORY != 0 => return Err(-ENOTDIR),
        vfs::S_IFCHR => {
            let (ma, mi) = fs::dev_of(&ino).unwrap();
            // /dev/ptmx は、となりの pts に端末の組 (devpts) がマウントしてあれば、そこの (Linux の devpts_acquire)
            let group = if (ma, mi) == (5, 2) && !ino.own_dev() {
                let pts = alloc::format!("{}pts", full.strip_suffix(full.rsplit('/').next().unwrap_or("")).unwrap_or(""));
                vfs::mount_root(&pts).and_then(|(root, _)| root.lookup("ptmx").ok()).filter(|p| p.own_dev())
            } else {
                None
            };
            let i = group.as_ref().unwrap_or(&ino);
            Some(if i.own_dev() { i.open_dev(flags as u32)? } else { Kind::of_dev(ma, mi, flags as u32)? })
        }
        vfs::S_IFBLK => {
            let (ma, mi) = fs::dev_of(&ino).unwrap();
            Some(file::open_blkdev(ma, mi, flags as u32)?)
        }
        vfs::S_IFIFO => {
            let p = fifo_pipe(&ino)?;
            let (r, w) = match accmode {
                file::O_RDONLY => (true, false),
                file::O_WRONLY => (false, true),
                _ => (true, true),
            };
            Some(Pipe::open_fifo(&p, r, w, flags as u32 & O_NONBLOCK != 0)?)
        }
        vfs::S_IFLNK => return Err(-40), // ELOOP (O_NOFOLLOW)
        vfs::S_IFSOCK => return Err(-6),  // ENXIO (unix ソケットは開けない。connect する)
        _ => {
            // リースをこわす (Linux の do_dentry_open の break_lease: 書く口なら外させ、読む口なら書くリースを下げさせる)
            if file::LEASES.load(core::sync::atomic::Ordering::Relaxed) != 0 && ino.meta().mode & S_IFMT == vfs::S_IFREG {
                file::locks().break_lease(ino.id(), accmode != file::O_RDONLY, flags as u32 & O_NONBLOCK != 0)?;
            }
            if direct && !ino.holds_data() {
                return Err(crate::why::inval());
            }
            // (書く口なら EROFS と ETXTBSY は上で見た: reg_write)
            // O_TRUNC は O_RDONLY でも切りつめる (書く許可は上で確かめた。Linux の do_open と同じ)。大きさが 0 の
            // ままでも時刻はいまに (Linux の handle_truncate は ATTR_MTIME | ATTR_CTIME も渡す)
            if flags & O_TRUNC != 0 {
                ino.ready(vfs::Soon::Truncate(0));
                vfs::drop_privs(&ino)?;
                let before = ino.meta().mtime;
                let _cut = Cutting::truncate(&ino, 0);
                ino.truncate(0)?;
                if ino.meta().mtime == before {
                    // 時刻を持たないファイルシステム (fusectl、securityfs、nsfs など: set_mtime が EPERM) は切りつめだけで
                    // 開く (Linux は setattr のないものを simple_setattr で 0 にする。シェルの > が EPERM にならない)
                    match ino.set_times(None, Some(crate::timer::stamp_ns())) {
                        Err(e) if e == -cred::EPERM => {}
                        r => r?,
                    }
                }
            }
            None
        }
    };
    if direct && matches!(&kind, Some(k) if !matches!(k, Kind::Ops(o) if o.bdev().is_some())) {
        return Err(crate::why::inval());
    }
    // 開いた口ごとのもの (Linux の f_op->open: FUSE の OPEN / OPENDIR と fh)
    let ino = match kind.is_none().then(|| ino.open_file(flags as u32)).flatten() {
        Some(r) => r?,
        None => ino,
    };
    // 名前つきのパイプ (FIFO): fstat や fchmod、/proc/PID/fd はそのファイルシステムの inode と開いたパス
    let fifo = matches!(kind, Some(Kind::PipeRead(_) | Kind::PipeWrite(_) | Kind::PipeRw(_))).then(|| (ino.clone(), at.clone()));
    if fifo.is_some() {
        inotify::file_event(&full, &ino, inotify::IN_OPEN);
    }
    if kind.is_none() {
        inotify::file_event(&full, &ino, inotify::IN_OPEN);
        // 切りつめたことは開いたあとに (Linux の do_open: vfs_open の fsnotify_open、それから handle_truncate)
        if flags & O_TRUNC != 0 && ino.meta().mode & S_IFMT == vfs::S_IFREG {
            inotify::change_event(&full, &ino, inotify::IN_MODIFY);
        }
    }
    // 閉じたら棚にしまってよいもの (file::Shelf): ext4 のふつうのファイルを、読むだけの口でほかの印なしに
    let reuse = kind.is_none() && flags & !SIMPLE_OPEN == 0 && ino.meta().mode & S_IFMT == vfs::S_IFREG && ino.fast_stat() && lsm_deny == 0;
    let kind = kind.unwrap_or_else(|| Kind::Inode(ino, at));
    let f = file::new(kind, file_flags(flags));
    f.borrow_mut().lsm_deny = lsm_deny;
    if let Some((i, _)) = &fifo {
        inotify::node_opened(i);
    }
    f.borrow_mut().fifo = fifo;
    if reuse {
        file::reuse_on(&f);
    }
    let fd = proc::current().files().add(f, flags & O_CLOEXEC != 0, 0)?;
    Ok(fd as i64)
}

pub fn close(fd: u64) -> R {
    let p = proc::current().files();
    if p.get(fd).is_none() {
        return Err(-EBADF);
    }
    // 閉じたもの (最後の参照なら OpenFile も) は、表を変え終わってから落とす
    let old = p.set(fd as usize, None);
    // 閉じるたびに (Linux の filp_close の f_op->flush: FUSE の FLUSH。その答えが close の答え)
    let r = flush_closed(old.as_ref().map(|f| &f.file));
    drop(old);
    // 棚のもので、マウントが変わる前のもの (もう開きなおせない) を捨てる
    file::shelf_prune(p);
    r.map(|_| 0)
}

/// fd の表から外したファイルを、落とす前に (Linux の filp_close の f_op->flush: FUSE の FLUSH。close、dup2 / dup3、
/// close_range、exec の close-on-exec、exit で表を捨てるとき)
pub fn flush_closed(f: Option<&FileRef>) -> Result<(), i64> {
    if let Some(f) = f.filter(|f| alloc::rc::Rc::strong_count(f) == 1)
        && let (Kind::Inode(ino, _), true) = (&f.borrow().kind, f.borrow().writable())
    {
        ino.write_closed();
    }
    let ino = f.and_then(|f| match &f.borrow().kind {
        Kind::Inode(i, _) if i.sleeps() => Some(i.clone()),
        _ => None,
    });
    ino.map_or(Ok(()), |i| i.flush())
}

pub fn lseek(fd: u64, off: i64, whence: u64) -> R {
    let f = file_of(fd)?;
    if f.borrow().flags & file::O_PATH != 0 {
        return Err(-EBADF);
    }
    // whence は、位置のないもの (ESPIPE) より先に (Linux の ksys_lseek)
    if whence > 4 {
        return Err(crate::why::inval());
    }
    file::pos_wait(&f)?;
    // SEEK_DATA と SEEK_HOLE は extent の木を読む: 借りる前に、眠って読んでおく
    if whence >= 3 {
        let ino = f.borrow().node().map(|(i, _)| i.clone());
        proc::io_restart(|| ino.as_ref().and_then(|i| i.seek_data(off.max(0) as u64, whence == 4)));
    }
    let n = f.borrow_mut().lseek(off, whence as u32)?;
    Ok(n as i64)
}

/// /dev/stdin や /proc/self/fd/N で、開いているものが名前のないもの (パイプ、ソケット、端末): そのもの [quirk tty-root-fdlink]。
/// 開くと stat はそれを分ける (Linux はパイプを開きなおし、端末はログインした人のもの。aios の端末は
/// root のものなので、開きなおすと書けない)。ほかの場所では探さない (ふつうの open を遅くしない)。相対の名前は、dirfd か
/// いまのディレクトリがそこにあるとき (Chromium は /proc を開いておき、そこから self/fd を開いて、その中の番号を stat する)
fn fd_link(dirfd: i64, path: &str) -> Option<file::FileRef> {
    let near = |p: &str| matches!(p.trim_start_matches('/').split('/').next(), Some("dev" | "proc"));
    if path.starts_with('/') {
        return if near(path) { fd_link_at("", path) } else { None };
    }
    let files = proc::current().files();
    if dirfd == AT_FDCWD {
        let cwd = files.cwd_spot().now();
        return if near(cwd.text()) { fd_link_at(cwd.text(), path) } else { None };
    }
    let dir = match &files.get(dirfd as u64)?.borrow().kind {
        Kind::Inode(_, p) if near(p.now().text()) => String::from(p.now().text()),
        _ => return None,
    };
    fd_link_at(&dir, path)
}

fn fd_link_at(dir: &str, path: &str) -> Option<file::FileRef> {
    if crate::parts::off(crate::parts::Part::TtyRootFdlink) {
        return None;
    }
    FD_LINK.val().and_then(|f| f(dir, path))
}

/// /proc/PID/fd/N をたどって開いているものを返すもの (procfs.rs の fd_link_file: main.rs が register_fd_link で置く。Linux では
/// proc の magic link の get_link)
static FD_LINK: crate::cell::Early<Option<fn(&str, &str) -> Option<file::FileRef>>> = crate::cell::Early::new(None);

pub fn register_fd_link(f: fn(&str, &str) -> Option<file::FileRef>) {
    FD_LINK.set(Some(f));
}

pub fn fstat(fd: u64, st: usize) -> R {
    let f = file_of(fd)?;
    lsm_file(PathOp::Getattr, &f)?;
    refresh(&f)?;
    let s = f.borrow().stat();
    out(st, &s.to_bytes())?;
    Ok(0)
}

pub fn newfstatat(dirfd: i64, pathp: usize, st: usize, flags: u64) -> R {
    let path = user_str(pathp)?;
    if path.is_empty() && flags & AT_EMPTY_PATH != 0 && dirfd != AT_FDCWD {
        return fstat(dirfd as u64, st);
    }
    if flags & AT_SYMLINK_NOFOLLOW == 0 && let Some(f) = fd_link(dirfd, &path) {
        let s = f.borrow().stat();
        out(st, &s.to_bytes())?;
        return Ok(0);
    }
    // 大きなロックなしの stat の覚えに (statc.rs。開いているディレクトリからのものは覚えない。「ない」も)
    let learn = (dirfd == AT_FDCWD || path.starts_with('/')) && flags & !(AT_SYMLINK_NOFOLLOW | 0x800) == 0;
    let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
    // LSM の決まりがあるときだけ、名前もいる
    let named = crate::security::path_mediated();
    let found = if named { target(dirfd, &path, flags).map(|(at, i)| (Some(at), i)) } else { at_path(dirfd, &path, flags).map(|i| (None, i)) };
    let (at, ino) = match found {
        Err(e) if e == -ENOENT && learn => {
            crate::statc::learn_missing(&path, follow);
            return Err(e);
        }
        r => r?,
    };
    if let Some(at) = at {
        lsm_on(PathOp::Getattr, &at.here(), &ino)?;
    }
    ino.getattr()?;
    let s = Stat::of_inode(&ino);
    out(st, &s.to_bytes())?;
    if learn && ino.fast_stat() {
        crate::statc::learn(&path, follow, &ino, mgtime(&ino));
    }
    Ok(0)
}

/// 開いたファイルの属性を stat の前に新しく (FUSE の GETATTR: vfs::Inode::getattr)
fn refresh(f: &FileRef) -> Result<(), i64> {
    let ino = f.borrow().node().map(|(i, _)| i.clone());
    ino.map_or(Ok(()), |i| i.getattr())
}

/// statx(2): newfstatat と同じものを struct statx で
/// Linux の multigrain の時刻のファイルシステム (ext4 と tmpfs)
fn mgtime(ino: &InodeRef) -> bool {
    const TMPFS_MAGIC: u64 = 0x0102_1994;
    matches!(fs_magic(ino), EXT4_SUPER_MAGIC | TMPFS_MAGIC)
}

pub fn statx(dirfd: i64, pathp: usize, flags: u64, mask: u32, buf: usize) -> R {
    const AT_NO_AUTOMOUNT: u64 = 0x800;
    const AT_STATX_SYNC_TYPE: u64 = 0x6000;
    const STATX__RESERVED: u32 = 0x8000_0000;
    // Linux の statx の順: mask の予約のビットと、SYNC の 2 つともと、知らないフラグ (EINVAL)。パスのまちがい
    // (空なのに AT_EMPTY_PATH がない ENOENT、読めない EFAULT) は、getname が持ってきてそのあと。それからたどる。
    // AT_EMPTY_PATH なら NULL でもよい
    let path = if pathp == 0 && flags & AT_EMPTY_PATH != 0 { Ok(String::new()) } else { user_str(pathp) };
    if mask & STATX__RESERVED != 0 || flags & AT_STATX_SYNC_TYPE == AT_STATX_SYNC_TYPE {
        return Err(crate::why::inval());
    }
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_NO_AUTOMOUNT | AT_EMPTY_PATH | AT_STATX_SYNC_TYPE) != 0 {
        return Err(crate::why::inval());
    }
    let path = path?;
    if path.is_empty() && flags & AT_EMPTY_PATH == 0 {
        return Err(-ENOENT);
    }
    let of_file = |f: &FileRef| {
        refresh(f)?;
        let b = f.borrow();
        let mg = b.node().is_some_and(|(i, _)| mgtime(i));
        let ext4 = b.node().filter(|(i, _)| fs_magic(i) == EXT4_SUPER_MAGIC).map(|(i, _)| i.clone());
        Ok::<_, i64>((b.stat(), mg, b.mount(), ext4))
    };
    let (s, mg, mnt, ext4) = if path.is_empty() {
        if dirfd == AT_FDCWD {
            let full = proc::current().files().cwd();
            let i = vfs::cwd_inode(&full)?;
            i.getattr()?;
            let ext4 = (fs_magic(&i) == EXT4_SUPER_MAGIC).then(|| i.clone());
            (Stat::of_inode(&i), mgtime(&i), vfs::mount_of(&full), ext4)
        } else {
            of_file(&file_of(dirfd as u64)?)?
        }
    } else if flags & AT_SYMLINK_NOFOLLOW == 0
        && let Some(f) = fd_link(dirfd, &path)
    {
        of_file(&f)?
    } else {
        // 大きなロックなしの statx の覚えに (statc.rs。newfstatat と同じ)
        let (learn, follow) = (dirfd == AT_FDCWD || path.starts_with('/'), flags & AT_SYMLINK_NOFOLLOW == 0);
        let (full, i) = match at_full(dirfd, &path, flags & AT_SYMLINK_NOFOLLOW) {
            Err(e) if e == -ENOENT && learn => {
                crate::statc::learn_missing(&path, follow);
                return Err(e);
            }
            r => r?,
        };
        lsm_on(PathOp::Getattr, &full, &i)?;
        i.getattr()?;
        let (s, mg) = (Stat::of_inode(&i), mgtime(&i));
        let mut b = s.to_statx(mask, mg, vfs::mount_of(&full));
        statx_more(&mut b, &s, mask, (fs_magic(&i) == EXT4_SUPER_MAGIC).then_some(&i));
        out(buf, &b)?;
        if learn && i.fast_stat() {
            crate::statc::learn(&path, follow, &i, mg);
        }
        return Ok(0);
    };
    let mut b = s.to_statx(mask, mg, mnt);
    statx_more(&mut b, &s, mask, ext4.as_ref());
    out(buf, &b)?;
    Ok(0)
}

const EXT4_SUPER_MAGIC: u64 = 0xef53;

/// ファイルシステムの印 (statfs の f_type)
fn fs_magic(ino: &InodeRef) -> u64 {
    u64::from_le_bytes(ino.statfs()[0..8].try_into().unwrap())
}

/// statx のブロック装置と ext4 のふつうのファイルのもの: ブロック装置は Linux の bdev_statx (STATX_DIOALIGN の
/// dma_alignment + 1 と論理ブロック、STATX_WRITE_ATOMIC はちぎれずに書ける区画だけ: unit_min、unit_max、segments_max
/// は 1、unit_max_opt は 0)。ext4 (ext4 は ext4 の inode) は ext4_getattr の STATX_WRITE_ATOMIC: 知っている印はいつも、
/// ちぎれずに書けるファイル (Inode::atomic_unit) なら s_awu_min と s_awu_max、unit_max_opt も s_awu_max
fn statx_more(b: &mut [u8; 256], s: &Stat, mask: u32, ext4: Option<&InodeRef>) {
    const STATX_DIOALIGN: u32 = 0x2000;
    const STATX_WRITE_ATOMIC: u32 = 0x10000;
    const STATX_ATTR_WRITE_ATOMIC: u64 = 0x40_0000;
    let mut got = u32::from_le_bytes(b[0..4].try_into().unwrap());
    let mut known = u64::from_le_bytes(b[56..64].try_into().unwrap());
    let mut attrs = u64::from_le_bytes(b[8..16].try_into().unwrap());
    // generic_fill_statx_atomic_writes
    let atomic = |b: &mut [u8; 256], got: &mut u32, known: &mut u64, attrs: &mut u64, unit: Option<(u32, u32)>, opt: bool| {
        *got |= STATX_WRITE_ATOMIC;
        *known |= STATX_ATTR_WRITE_ATOMIC;
        if let Some((min, max)) = unit {
            *attrs |= STATX_ATTR_WRITE_ATOMIC;
            b[168..172].copy_from_slice(&min.to_le_bytes());
            b[172..176].copy_from_slice(&max.to_le_bytes());
            b[176..180].copy_from_slice(&1u32.to_le_bytes());
            b[184..188].copy_from_slice(&if opt { max } else { 0 }.to_le_bytes());
        }
    };
    match s.mode & S_IFMT {
        vfs::S_IFBLK if mask & (STATX_DIOALIGN | STATX_WRITE_ATOMIC) != 0 => {
            let d = s.rdev;
            let (ma, mi) = ((((d >> 32) & 0xffff_f000) | ((d >> 8) & 0xfff)) as u32, (((d >> 12) & 0xffff_ff00) | (d & 0xff)) as u32);
            // そのディスクを開いて (Linux の blkdev_get_no_open) 聞く
            let Ok(Kind::Ops(o)) = file::open_blkdev(ma, mi, 0) else { return };
            if mask & STATX_DIOALIGN != 0
                && let Some((mem, off)) = o.dio_align()
            {
                got |= STATX_DIOALIGN;
                b[152..156].copy_from_slice(&mem.to_le_bytes());
                b[156..160].copy_from_slice(&off.to_le_bytes());
            }
            if mask & STATX_WRITE_ATOMIC != 0
                && let Some(unit) = o.atomic_unit()
            {
                atomic(b, &mut got, &mut known, &mut attrs, Some(unit), false);
            }
        }
        vfs::S_IFREG if mask & STATX_WRITE_ATOMIC != 0 && let Some(i) = ext4 => atomic(b, &mut got, &mut known, &mut attrs, i.atomic_unit(), true),
        _ => return,
    }
    b[0..4].copy_from_slice(&got.to_le_bytes());
    b[8..16].copy_from_slice(&attrs.to_le_bytes());
    b[56..64].copy_from_slice(&known.to_le_bytes());
}

/// access(2): 実 uid/gid で確かめる (AT_EACCESS なら実効)
pub fn faccessat(dirfd: i64, pathp: usize, mode: u64, flags: u64) -> R {
    const AT_EACCESS: u64 = 0x200;
    const EROFS: i64 = 30;
    // mode と flags は int。知らないビットは、パスを見る前に
    if mode as u32 & !7 != 0 || flags as u32 as u64 & !(AT_EACCESS | AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(crate::why::inval());
    }
    let want = (mode & 7) as u32;
    let flags_at = flags & (AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH);
    let path = user_str(pathp)?;
    // 書けるか、実行できるかは、マウントの印も見る (パスがいる)
    let (at, ino) = if want & (cred::W | cred::X) == 0 { (None, at_path(dirfd, &path, flags_at)?) } else { target(dirfd, &path, flags_at).map(|(at, i)| (Some(at), i))? };
    let m = ino.meta();
    let kind = m.mode & S_IFMT;
    let (ro, attrs) = at.map_or((false, 0), |at| vfs::mount_says(&at.here(), ino.id().0));
    // Linux の do_faccessat の順: noexec のマウントのふつうのファイルは実行できない
    if want & cred::X != 0 && kind == vfs::S_IFREG && attrs & vfs::ATTR_NOEXEC != 0 {
        return Err(-cred::EACCES);
    }
    // それから inode_permission: 書くなら、読むだけのファイルシステムの EROFS (装置とパイプはよい)、変えられないもの
    // (chattr +i) の EPERM を、mode を見る前に
    let plain = matches!(kind, vfs::S_IFREG | vfs::S_IFDIR | vfs::S_IFLNK);
    if want & cred::W != 0 {
        if plain && vfs::sb_readonly(ino.id().0) {
            return Err(-EROFS);
        }
        if ino.immutable() {
            return Err(-cred::EPERM);
        }
    }
    // サーバーが決めるもの (FUSE の ACCESS: F_OK も聞く)
    match ino.access(want) {
        Some(r) => r?,
        // ファイルシステムの許し (FUSE の default_permissions の聞きなおしと ACL も) を、実の id で (Linux の
        // access_override_creds と inode_permission)
        None if want != 0 => {
            let c = cred::current();
            if flags & AT_EACCESS == 0 {
                vfs::may(&ino, &m, &c.access_override(), want)?;
            } else {
                vfs::may(&ino, &m, c, want)?;
            }
        }
        None => {}
    }
    // 許されても、読むだけのマウントなら (SUSv2)
    if want & cred::W != 0 && plain && ro { Err(-EROFS) } else { Ok(0) }
}

pub fn readlinkat(dirfd: i64, pathp: usize, buf: usize, len: usize) -> R {
    // 大きさは int (0 以下は、パスを見る前に EINVAL)
    if len == 0 || len > i32::MAX as usize {
        return Err(crate::why::inval());
    }
    let path = user_str(pathp)?;
    // 空のパスは dirfd そのもの (O_PATH|O_NOFOLLOW で開いたリンク)。リンクでなければ ENOENT (Linux の do_readlinkat)
    let ino = if path.is_empty() {
        let i = if dirfd == AT_FDCWD {
            vfs::cwd_inode(&proc::current().files().cwd())?
        } else {
            match inode_of(dirfd as u64) {
                Err(e) if e == -EINVAL => return Err(-ENOENT),
                r => r?,
            }
        };
        if i.meta().mode & S_IFMT != vfs::S_IFLNK {
            return Err(-ENOENT);
        }
        i
    } else {
        at_path(dirfd, &path, AT_SYMLINK_NOFOLLOW)?
    };
    let t = proc::io_restart(|| ino.readlink()).map_err(|e| if e == -EINVAL { crate::why::not_link(&path) } else { e })?;
    let n = t.len().min(len);
    out(buf, &t.as_bytes()[..n])?;
    Ok(n as i64)
}

pub fn getdents64(fd: u64, buf: usize, len: usize) -> R {
    let v = dents(fd, len.min(file::DENTS_MAX))?;
    out(buf, &v)?;
    Ok(v.len() as i64)
}

/// fd のディレクトリの、つぎの len バイトまで (struct linux_dirent64 の並び)
pub fn dents(fd: u64, len: usize) -> Result<Vec<u8>, i64> {
    let f = file_of(fd)?;
    if f.borrow().flags & file::O_PATH != 0 {
        return Err(-EBADF);
    }
    // ディレクトリなら読む前に fanotify の許し (Linux の iterate_dir の fsnotify_file_perm: ディレクトリでないものは先に ENOTDIR)
    if matches!(&f.borrow().kind, Kind::Inode(i, _) if i.meta().is_dir()) {
        file::access_perm(&f)?;
    }
    let mut v = Vec::new();
    // 一覧のブロックを、開いたファイルを借りる前に
    let first = match &*f.borrow() {
        o => match &o.kind {
            Kind::Inode(i, _) if o.offset == 0 && i.page_cacheable() => Some(i.clone()),
            _ => None,
        },
    };
    if let Some(i) = first {
        i.ready(vfs::Soon::List);
    }
    // 答えを待って眠るもの (FUSE の READDIR): 開いたファイルを借りずに
    let own = match &f.borrow().kind {
        Kind::Inode(i, _) if i.sleeps() && i.meta().is_dir() => Some(i.clone()),
        _ => None,
    };
    let r = match own {
        Some(i) => {
            let pos = f.borrow().offset as u64;
            match i.getdents(pos, len, &mut v) {
                Some(r) => r.map(|next| f.borrow_mut().offset = next as usize),
                None => f.borrow_mut().getdents(&mut v, len),
            }
        }
        None => f.borrow_mut().getdents(&mut v, len),
    };
    // 読んだディレクトリの atime (Linux の iterate_dir: 消されたもの (ENOENT) とディレクトリでないもののほか、
    // 入れ物が小さい (EINVAL) ときも)
    // (開いたファイルを借りたまま書かない: ext4 は書き出しで眠ることがある)
    if !matches!(r, Err(e) if e == -ENOTDIR || e == -vfs::ENOENT)
        && let Some((i, path)) = inode_path(&f)
    {
        // 読んだ (Linux の iterate_dir の fsnotify_access: 終わりでも、入れ物が小さくても)
        if !f.borrow().nonotify {
            inotify::file_event(&path, &i, inotify::IN_ACCESS);
        }
        let flags = f.borrow().flags;
        vfs::file_accessed(&i, &path, flags);
    }
    r?;
    Ok(v)
}

pub fn mkdirat(dirfd: i64, pathp: usize, mode: u64) -> R {
    let path = user_str(pathp)?;
    let p = last_at(dirfd, &path)?;
    // . と .. と / はもうある。name/ はよい (ディレクトリを作る)。Linux と同じく、あれば書けなくても (砂場の
    // landlock でも、読むだけのマウントでも) EEXIST (mkdir -p や create_dir_all がそれで「ある」とわかる。前は
    // landlock が先で EACCES: aibox の中の aish の write が、書けるディレクトリに書けなかった)
    if p.last != vfs::Last::Norm {
        return Err(-EEXIST);
    }
    p.name_ok()?;
    p.dir.ready(vfs::Soon::Create(&p.name, true));
    if p.dir.lookup(&p.name).is_ok() {
        return Err(-EEXIST);
    }
    p.dir.no_new()?;
    let full = p.full();
    make_dir(&p.dir, &p.name, &full, mode)?;
    Ok(0)
}

pub fn mknodat(dirfd: i64, pathp: usize, mode: u64, dev: u64) -> R {
    // Linux の mknodat は mode が umode_t (16 ビット)、dev が unsigned int。種類は名前をたどる前に見る (may_mknod:
    // ディレクトリは EPERM、知らない種類は EINVAL)。dev は new_decode_dev (minor の上は 20 ビットめから)
    let (mode, dev) = (mode as u16 as u32, dev as u32);
    let (major, minor) = ((dev >> 8) & 0xfff, (dev & 0xff) | ((dev >> 12) & 0xfff00));
    let node = match mode & S_IFMT {
        vfs::S_IFIFO => NewNode::Fifo,
        vfs::S_IFSOCK => NewNode::Sock,
        vfs::S_IFCHR => NewNode::Dev(major, minor),
        vfs::S_IFBLK => NewNode::Blk(major, minor),
        0 | vfs::S_IFREG => NewNode::File,
        vfs::S_IFDIR => return Err(-cred::EPERM),
        _ => return Err(crate::why::inval()),
    };
    let path = user_str(pathp)?;
    let p = last_at(dirfd, &path)?;
    // あれば landlock より先に EEXIST (Linux と同じ)
    new_name(&p, false)?;
    let full = p.full();
    let (parent, name) = (p.dir, p.name);
    vfs::check_writable(&full)?;
    crate::security::path_mknod(&full, mode, dev as u64)?;
    let c = cred::current();
    // Linux と同じく、あれば書けなくても EEXIST (mkdir -p や create_dir_all がそれで「ある」とわかる)
    if parent.lookup(&name).is_ok() {
        return Err(-EEXIST);
    }
    parent_writable(&c, &parent)?;
    // 装置は CAP_MKNOD (vfs_mknod: 書けるかのあと)。文字の装置の 0:0 は overlayfs の whiteout で、だれでも作れる
    let whiteout = mode & S_IFMT == vfs::S_IFCHR && dev == 0;
    if matches!(node, NewNode::Dev(..) | NewNode::Blk(..)) && !whiteout && !c.capable(cred::CAP_MKNOD) {
        return Err(-cred::EPERM);
    }
    break_deleg(&parent)?;
    let ino = parent.create(&name, mode & 0o7777 & !umask(), node)?;
    own_new(&c, &parent, &ino)?;
    inotify::entry(&parent, &name, &ino, inotify::IN_CREATE);
    Ok(0)
}

/// unix ソケットの bind (Linux の unix_bind_bsd): mknod と同じく最後の名前を作る (S_IFSOCK。許可はソケットの許可
/// (fchmod で変わる。はじめは 0777) から umask を引いたもの)。あれば EADDRINUSE (Linux と同じく、前のものが残って
/// いれば、使う側が unlink してから bind する)。作った inode (ソケットが持っておく: 名前を消されても、つなぐ相手は
/// この inode で見つける) と、その親と名前 (unbind_sock 用)
pub fn bind_sock(path: &str, mode: u32) -> Result<(InodeRef, InodeRef, String, String), i64> {
    const EADDRINUSE: i64 = 98;
    let p = last_at(AT_FDCWD, path)?;
    new_name(&p, false).map_err(|e| if e == -EEXIST { -EADDRINUSE } else { e })?;
    let full = p.full();
    let (parent, name) = (p.dir, p.name);
    vfs::check_writable(&full)?;
    // LSM: AF_UNIX の bind は mknod (Linux の unix_bind も vfs_mknod)
    crate::security::path_mknod(&full, vfs::S_IFSOCK, 0)?;
    let c = cred::current();
    parent_writable(&c, &parent)?;
    break_deleg(&parent)?;
    let ino = parent.create(&name, mode & 0o7777 & !umask(), NewNode::Sock)?;
    own_new(&c, &parent, &ino)?;
    inotify::entry(&parent, &name, &ino, inotify::IN_CREATE);
    Ok((ino, parent, name, full))
}

/// bind_sock で作った名前を消す (もう名前のあるソケットだった: Linux の unix_bind_bsd の vfs_unlink。許可は見ない)
pub fn unbind_sock(parent: &InodeRef, name: &str) {
    let child = if inotify::active() { parent.lookup(name).ok() } else { None };
    if parent.unlink(name, false).is_ok()
        && let Some(c) = child
    {
        inotify::entry(parent, name, &c, inotify::IN_DELETE);
    }
}

/// unix ソケットの connect / sendto の相手 (Linux の unix_find_bsd): パスをたどり (リンクも)、書ける (W) ものか。
/// ソケットのファイルでなくても、ここでは inode を返す (ECONNREFUSED は呼ぶほうで)。たどったパスも (landlock の RESOLVE_UNIX)
pub fn find_sock(path: &str) -> Result<(String, InodeRef), i64> {
    let (full, i) = vfs::lookup(&proc::current().files().cwd(), path, true)?;
    proc::current_cred_ref().check(&i.meta(), PW)?;
    Ok((full, i))
}

pub fn unlinkat(dirfd: i64, pathp: usize, flags: u64) -> R {
    if flags & !AT_REMOVEDIR != 0 {
        return Err(crate::why::inval());
    }
    let path = user_str(pathp)?;
    let p = last_at(dirfd, &path)?;
    if p.last == vfs::Last::Norm && !p.slash {
        learn_parent(&p);
    }
    // 最後が . .. / なら (Linux の do_rmdir と do_unlinkat): rmdir は .. が ENOTEMPTY、. が EINVAL、/ が EBUSY。
    // unlink はどれも EISDIR
    match (p.last, flags & AT_REMOVEDIR != 0) {
        (vfs::Last::Norm, _) => {}
        (vfs::Last::DotDot, true) => return Err(-ENOTEMPTY),
        (vfs::Last::Dot, true) => return Err(crate::why::inval()),
        (vfs::Last::Root, true) => return Err(-EBUSY),
        (_, false) => return Err(-EISDIR),
    }
    vfs::check_writable(&p.full())?;
    p.name_ok()?;
    p.dir.ready(vfs::Soon::Remove(&p.name));
    // unlink の name/: なければ ENOENT、ディレクトリなら EISDIR、ほか (リンクも) は ENOTDIR (Linux の slashes)
    if p.slash && flags & AT_REMOVEDIR == 0 {
        return Err(match p.dir.lookup(&p.name) {
            Err(e) => e,
            Ok(i) if i.meta().is_dir() => -EISDIR,
            Ok(_) => -ENOTDIR,
        });
    }
    let full = p.full();
    let (parent, name) = (p.dir, p.name);
    let names = Names::hold(&parent);
    // LSM: landlock の REMOVE_DIR か REMOVE_FILE、AppArmor は消すものの持ち主で (要る LSM だけが引く: common_perm_rm)
    crate::security::path_unlink(&full, &parent, &name, flags & AT_REMOVEDIR != 0)?;
    let c = cred::current();
    // 消せなくても、ないものは ENOENT (Linux は名前を引いてから may_delete。引くのは許可がないときだけ)
    if let Err(e) = parent_writable(&c, &parent) {
        return Err(match parent.lookup(&name) {
            Err(le) if le == -ENOENT => le,
            _ => e,
        });
    }
    sticky_ok(&c, &parent, &name)?;
    let mounts = vfs::mounts_on(&parent, &name, &full, Some(flags & AT_REMOVEDIR != 0))?;
    break_deleg(&parent)?;
    if flags & AT_REMOVEDIR == 0
        && file::LEASES.load(core::sync::atomic::Ordering::Relaxed) != 0
        && let Ok(t) = parent.lookup(&name)
    {
        break_deleg(&t)?;
    }
    // 消えたものへの inotify のため。見張っている人がいるときだけ持っておく (持っていると ext4 は、
    // 消したファイルをまだ使われているものとして orphan のリストに入れ、手を放したときに片づけることになる)
    let dir = flags & AT_REMOVEDIR != 0;
    // cwd にしている人のいるディレクトリも (vfs::removed)
    let here = dir && parent.lookup(&name).is_ok_and(|i| proc::seated(i.id()));
    let victim = if here || inotify::active() { parent.lookup(&name).ok() } else { None };
    names.still()?;
    let held = vfs::forget_path(&full);
    parent.unlink(&name, flags & AT_REMOVEDIR != 0)?;
    drop(names);
    if let Some(id) = held {
        vfs::forget_gone(id);
    }
    vfs::detach_mounts(&mounts);
    if dir {
        vfs::dir_gone();
    }
    if here && let Some(v) = &victim {
        vfs::removed(v);
    }
    // Linux と同じ順: 消えたもの (リンクの数が変わった IN_ATTRIB、なくなれば DELETE_SELF と IGNORED)、それから親に DELETE
    if let Some(v) = victim {
        if !dir {
            inotify::self_event(&v, inotify::IN_ATTRIB);
        }
        if dir {
            inotify::gone(&v);
        } else if v.meta().nlink == 0 {
            inotify::gone_when_closed(&v);
        }
        inotify::entry(&parent, &name, &v, inotify::IN_DELETE | if dir { inotify::IN_ISDIR } else { 0 });
    }
    Ok(0)
}

pub fn symlinkat(targetp: usize, dirfd: i64, pathp: usize) -> R {
    let target = user_str(targetp)?;
    // 中身が空のリンクは作れない (Linux の getname)
    if target.is_empty() {
        return Err(-ENOENT);
    }
    let path = user_str(pathp)?;
    let p = last_at(dirfd, &path)?;
    // Linux と同じく、あれば書けなくても (landlock でも) EEXIST。長いリンクは、inode に入らず、ブロックに書く
    new_name(&p, target.len() >= 60)?;
    let full = p.full();
    let (parent, name) = (p.dir, p.name);
    vfs::check_writable(&full)?;
    crate::security::path_symlink(&full)?;
    let c = cred::current();
    parent_writable(&c, &parent)?;
    break_deleg(&parent)?;
    let ino = parent.create(&name, 0o777, NewNode::Symlink(target))?;
    own_new(&c, &parent, &ino)?;
    inotify::entry(&parent, &name, &ino, inotify::IN_CREATE);
    Ok(0)
}

pub fn linkat(olddir: i64, oldp: usize, newdir: i64, newp: usize, flags: u64) -> R {
    if flags & !(AT_SYMLINK_FOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(crate::why::inval());
    }
    let follow = if flags & AT_SYMLINK_FOLLOW != 0 { 0 } else { AT_SYMLINK_NOFOLLOW };
    // AT_EMPTY_PATH で fd が inode でないもの (パイプなど) は、Linux では別のマウント (pipefs) のもの: None
    let old = user_str(oldp)?;
    let other = flags & AT_EMPTY_PATH != 0 && olddir != AT_FDCWD && old.is_empty() && file_of(olddir as u64)?.borrow().node().is_none();
    let from = if other { None } else { Some(target(olddir, &old, follow | (flags & AT_EMPTY_PATH))?) };
    // Linux の順: 元をたどり、新しい名前の親とその名前 (あれば EEXIST)、ファイルシステムがちがえば EXDEV、
    // ディレクトリは最後に EPERM (vfs_link)
    let path = user_str(newp)?;
    let p = last_at(newdir, &path)?;
    new_name(&p, false)?;
    let Some((from, ino)) = from else { return Err(-vfs::EXDEV) };
    // 同じファイルシステムでも、マウントがちがえば EXDEV (Linux の old_path.mnt != new_path.mnt)
    let src = from.here();
    if p.dir.id().0 != ino.id().0 || vfs::mount_of(&src).0 != vfs::mount_of(&p.home()).0 {
        return Err(-vfs::EXDEV);
    }
    // new_name が読んだもののほかに、つなぐ元の inode も。眠ったなら、どちらも、名前ももう 1 度
    let turn = crate::smp::turn();
    ino.ready(vfs::Soon::Attr);
    if crate::smp::turn() != turn {
        proc::ready_together(|again| {
            vfs::ready_or_again(&p.dir, vfs::Soon::Create(&p.name, false), again);
            vfs::ready_or_again(&ino, vfs::Soon::Attr, again);
        });
        if p.dir.lookup(&p.name).is_ok() {
            return Err(-EEXIST);
        }
    }
    may_linkat(&ino)?;
    if ino.meta().is_dir() {
        return Err(-vfs::EPERM);
    }
    let full = p.full();
    let (parent, name) = (p.dir, p.name);
    vfs::check_writable(&full)?;
    // LSM (security_path_link): 作るところの MAKE_* と、ほかのディレクトリのものをつなぐなら両方に REFER (landlock)、
    // 新しい名前と、つなぐ元の組 (AppArmor の profile_path_link)
    crate::security::path_link(&src, &full, &ino)?;
    parent_writable(&cred::current(), &parent)?;
    break_deleg(&parent)?;
    break_deleg(&ino)?;
    parent.link(&name, &ino)?;
    // Linux の fsnotify_link の順: リンクの数が変わった ATTRIB、それから親に CREATE
    inotify::self_event(&ino, inotify::IN_ATTRIB);
    inotify::entry(&parent, &name, &ino, inotify::IN_CREATE);
    Ok(0)
}

pub fn renameat(olddir: i64, oldp: usize, newdir: i64, newp: usize, flags: u64) -> R {
    const RENAME_NOREPLACE: u64 = 1;
    const RENAME_EXCHANGE: u64 = 2;
    const RENAME_WHITEOUT: u64 = 4;
    if flags & !(RENAME_NOREPLACE | RENAME_EXCHANGE | RENAME_WHITEOUT) != 0 || (flags & RENAME_EXCHANGE != 0 && flags != RENAME_EXCHANGE) {
        return Err(crate::why::inval());
    }
    // Linux の do_renameat2 と同じ順に: 両方の親 (消したディレクトリでもまだよい)、ファイルシステムがちがえば EXDEV、
    // 最後が . .. / なら EBUSY (新しいほうは NOREPLACE なら EEXIST)、読むだけのマウントなら EROFS、それから名前を
    // 引く (消したディレクトリの中は ENOENT、元がなければ ENOENT)
    let (opath, npath) = (user_str(oldp)?, user_str(newp)?);
    vfs::renames_ready()?;
    let o = last_at_dead(olddir, &opath)?;
    let n = last_at_dead(newdir, &npath)?;
    if o.dir.id().0 != n.dir.id().0 || vfs::mount_of(&o.home()).0 != vfs::mount_of(&n.home()).0 {
        return Err(-vfs::EXDEV);
    }
    if o.last != vfs::Last::Norm {
        return Err(-EBUSY);
    }
    if n.last != vfs::Last::Norm {
        return Err(if flags & RENAME_NOREPLACE != 0 { -EEXIST } else { -EBUSY });
    }
    vfs::check_writable(&o.full())?;
    vfs::check_writable(&n.full())?;
    o.alive()?;
    o.name_ok()?;
    // 行き先を先に: 書きだまりを待って、長く眠ることがある (そのあいだに、先に読んだものは捨てられる)
    let (od, nd) = (o.dir.id(), n.dir.id());
    proc::ready_together(|again| {
        let goes = |p: &vfs::Parent, to: u64| vfs::ready_or_again(&p.dir, if od == nd { vfs::Soon::Look(&p.name) } else { vfs::Soon::Move(&p.name, to) }, again);
        vfs::ready_or_again(&n.dir, vfs::Soon::Replace(&n.name), again);
        goes(&o, nd.1);
        if flags & RENAME_EXCHANGE != 0 {
            goes(&n, od.1);
        }
    });
    let names = Names::hold(&o.dir);
    let moving = o.dir.lookup(&o.name)?;
    n.alive()?;
    n.name_ok()?;
    // 行き先は覚えていても聞きなおす (Linux の LOOKUP_RENAME_TARGET)
    let target = n.dir.lookup_fresh(&n.name).ok();
    if target.is_none() {
        n.dir.no_new()?;
    }
    if flags & RENAME_NOREPLACE != 0 && target.is_some() {
        return Err(-EEXIST);
    }
    if flags & RENAME_EXCHANGE != 0 && target.is_none() {
        return Err(-ENOENT);
    }
    // 自分の下へは動かせない (EINVAL)。動かすものの上にあるものへは、上書きできない (ENOTEMPTY。Linux の lock_rename の
    // trap)。Linux 7 からは、名前を引いたすぐあと (__start_renaming) で、下の name/ のしらべより先
    let (odir, ndir, ofull, nfull) = (o.home(), n.home(), o.full(), n.full());
    let under = |a: &str, b: &str| b == a || b.starts_with(&alloc::format!("{}/", a));
    if odir != ndir {
        if moving.meta().is_dir() && under(&ofull, &ndir) {
            return Err(crate::why::inval());
        }
        if target.is_some() && under(&nfull, &odir) {
            return Err(if flags & RENAME_EXCHANGE != 0 { -EINVAL } else { -ENOTEMPTY });
        }
    }
    // name/ はディレクトリのもの (EXCHANGE なら、それぞれがそれぞれの名前の)
    if flags & RENAME_EXCHANGE != 0 && n.slash && !target.as_ref().is_some_and(|t| t.meta().is_dir()) {
        return Err(-ENOTDIR);
    }
    if !moving.meta().is_dir() && (o.slash || (flags & RENAME_EXCHANGE == 0 && n.slash)) {
        return Err(-ENOTDIR);
    }
    // 同じもの (同じ inode を指す 2 つの名前) なら何もしない (Linux と同じ)
    if target.as_ref().is_some_and(|t| t.id() == moving.id()) {
        return Ok(0);
    }
    let (op, oname, np, nname) = (&o.dir, &o.name, &n.dir, &n.name);
    // LSM (security_path_rename): landlock は元を消して、先に作る (先にあるものは消す。ディレクトリをまたぐなら両方に
    // REFER も)、AppArmor は入れかえなら先のものも、元のものも、「読んで消す」と「作って書く」。名前は引いたもの
    // (moving、target) を使う (Linux の do_renameat2 も 1 度引いた dentry で: 前はここと、下の上書きされたものを見る
    // ところで、同じ名前を 4 度引きなおしていた)
    crate::security::path_rename(&crate::security::Rename { old: &ofull, new: &nfull, moving: &moving, target: target.as_ref(), exchange: flags & RENAME_EXCHANGE != 0, whiteout: flags & RENAME_WHITEOUT != 0 })?;
    // Linux の vfs_rename と同じ順: 元を消せるか (親に書けて sticky も)、先に作れるか (あれば消せるか、種類が合うか)
    let c = cred::current();
    parent_writable(&c, op)?;
    sticky_ok(&c, op, oname)?;
    parent_writable(&c, np)?;
    if let Some(t) = &target {
        sticky_ok(&c, np, nname)?;
        if flags & RENAME_EXCHANGE == 0 {
            match (moving.meta().is_dir(), t.meta().is_dir()) {
                (true, false) => return Err(-ENOTDIR),
                (false, true) => return Err(-EISDIR),
                _ => {}
            }
        }
    }
    // ほかの親へ移るディレクトリは、その .. を書きかえるので、それ自身にも書けること (Linux の vfs_rename)
    if odir != ndir {
        if moving.meta().is_dir() {
            c.check(&moving.meta(), PW)?;
        }
        if flags & RENAME_EXCHANGE != 0
            && let Some(t) = &target
            && t.meta().is_dir()
        {
            c.check(&t.meta(), PW)?;
        }
    }
    // delegation をこわす (Linux の vfs_rename の try_break_deleg の順)
    break_deleg(op)?;
    if odir != ndir {
        break_deleg(np)?;
    }
    // マウント先 (Linux の vfs_rename の is_local_mountpoint)
    let above = vfs::mounts_on(op, oname, &ofull, None)?;
    let mounts = if target.is_some() { vfs::mounts_on(np, nname, &nfull, None)? } else { Vec::new() };
    if !moving.meta().is_dir() {
        break_deleg(&moving)?;
    }
    if let Some(t) = &target
        && !t.meta().is_dir()
    {
        break_deleg(t)?;
    }
    // 名前を変えたものを、文字のパスで覚えている人がいるかもしれないか (vfs::renamed): ディレクトリはいつも (中のものも)、ほかは
    // だれかが持っているか、ほかの namespace でのマウント先のときだけ
    let known = |i: &InodeRef, mounted: bool| mounted || i.meta().is_dir() || i.others(alloc::rc::Rc::strong_count(i));
    names.still()?;
    if known(&moving, !above.is_empty()) {
        vfs::may_move(&ofull, &nfull)?;
        vfs::renaming(&moving);
    }
    if flags & RENAME_EXCHANGE != 0 {
        if known(target.as_ref().unwrap(), !mounts.is_empty()) {
            vfs::may_move(&nfull, &ofull)?;
            vfs::renaming(target.as_ref().unwrap());
        }
        op.exchange(oname, np, nname)?;
        drop(names);
        // 2 つの名前の覚えも捨てる (ふつうの rename と同じ。残すと、入れかえる前の inode を持ったままになり、
        // あとで消しても片づかない: orphan のまま残った)
        let (ofull, nfull) = (o.full(), n.full());
        vfs::forget(&ofull);
        vfs::forget(&nfull);
        let other = target.as_ref().unwrap();
        let both = [vfs::Moved { from: &ofull, to: &nfull, ino: &moving }, vfs::Moved { from: &nfull, to: &ofull, ino: other }];
        if both.iter().any(|m| known(m.ino, !above.is_empty() || !mounts.is_empty())) {
            vfs::renamed(&both);
        }
        // Linux と同じく 2 回 (それぞれの cookie で)
        for (from_dir, from, to_dir, to, ino) in [(op, oname, np, nname, &moving), (np, nname, op, oname, target.as_ref().unwrap())] {
            inotify::rename(from_dir, from, to_dir, to, ino, None);
        }
        return Ok(0);
    }
    // 上書きされるもの (同じもののときは上で返している)
    let replaced = target;
    if flags & RENAME_WHITEOUT != 0 {
        // 印の持ち主は呼んだ人 (Linux の shmem_whiteout と ext4_whiteout_for_rename)。だれでも作れて、作った知らせはない
        if let Some(w) = op.rename_whiteout(oname, np, nname)? {
            own_new(&c, op, &w)?;
        }
    } else if flags & RENAME_NOREPLACE != 0 {
        op.rename_noreplace(oname, np, nname)?;
    } else {
        op.rename(oname, np, nname)?;
    }
    drop(names);
    let (ofull, nfull) = (o.full(), n.full());
    vfs::forget(&ofull);
    vfs::forget(&nfull);
    vfs::detach_mounts(&mounts);
    if let Some(r) = &replaced
        && r.meta().is_dir()
        && proc::seated(r.id())
    {
        vfs::removed(r);
    }
    if known(&moving, !above.is_empty()) {
        vfs::renamed(&[vfs::Moved { from: &ofull, to: &nfull, ino: &moving }]);
    }
    inotify::rename(op, oname, np, nname, &moving, replaced.as_ref());
    if let Some(r) = replaced
        && (r.meta().is_dir() || r.meta().nlink == 0)
    {
        if r.meta().is_dir() {
            vfs::dir_gone();
            inotify::gone(&r);
        } else {
            inotify::gone_when_closed(&r);
        }
    }
    Ok(0)
}

/// vm.memfd_noexec (0 から 2)
pub static MEMFD_NOEXEC: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// memfd_create: どこにも名前のない tmpfs のファイル (Wayland の共有メモリなど)
pub fn memfd_create(name: usize, flags: u64) -> R {
    use crate::tmpfs::{F_SEAL_EXEC, F_SEAL_SEAL};
    const MFD_CLOEXEC: u64 = 1;
    const MFD_ALLOW_SEALING: u64 = 2;
    const MFD_EXEC: u64 = 0x10;
    const MFD_NOEXEC_SEAL: u64 = 8;
    if flags & !(MFD_CLOEXEC | MFD_ALLOW_SEALING | MFD_EXEC | MFD_NOEXEC_SEAL) != 0 || flags & (MFD_EXEC | MFD_NOEXEC_SEAL) == MFD_EXEC | MFD_NOEXEC_SEAL {
        return Err(crate::why::inval());
    }
    // vm.memfd_noexec: どちらとも言わないものは、0 なら MFD_EXEC、1 からは MFD_NOEXEC_SEAL。2 なら MFD_EXEC は断る
    // (Linux の check_sysctl_memfd_noexec)
    let scope = MEMFD_NOEXEC.load(core::sync::atomic::Ordering::Relaxed);
    let flags = if flags & (MFD_EXEC | MFD_NOEXEC_SEAL) == 0 && scope >= 1 { flags | MFD_NOEXEC_SEAL } else { flags };
    if flags & MFD_NOEXEC_SEAL == 0 && scope >= 2 {
        return Err(-EACCES);
    }
    let name = user_str(name)?;
    // 封: MFD_ALLOW_SEALING がなければ「もう封はつけられない」から。MFD_NOEXEC_SEAL は封ができて、実行できない
    let seals = if flags & MFD_NOEXEC_SEAL != 0 {
        F_SEAL_EXEC
    } else if flags & MFD_ALLOW_SEALING != 0 {
        0
    } else {
        F_SEAL_SEAL
    };
    let c = crate::cred::current();
    // だれでも読み書き実行できる名前のないファイル (Linux の __shmem_file_setup の 0777。MFD_NOEXEC_SEAL なら実行はなし)
    let mode = if flags & MFD_NOEXEC_SEAL != 0 { 0o666 } else { 0o777 };
    let ino = crate::tmpfs::anon_file(c.fsuid, c.fsgid, mode, seals);
    let f = file::new(Kind::Inode(ino, crate::home::Spot::nowhere(alloc::format!("memfd:{} (deleted)", name))), file::O_RDWR);
    let fd = proc::current().files().add(f, flags & MFD_CLOEXEC != 0, 0)?;
    Ok(fd as i64)
}

pub fn ftruncate(fd: u64, len: i64) -> R {
    // Linux の do_sys_ftruncate と同じ順: 長さが負なら EINVAL、fd がない (O_PATH も) なら EBADF、ふつうのファイルを
    // 書く口で開いたものでなければ EINVAL
    if len < 0 {
        return Err(crate::why::inval());
    }
    let f = file_of(fd)?;
    if f.borrow().flags & file::O_PATH != 0 {
        return Err(-EBADF);
    }
    let ino = match &f.borrow().kind {
        Kind::Inode(i, _) if i.meta().mode & S_IFMT == vfs::S_IFREG => i.clone(),
        _ => return Err(crate::why::inval()),
    };
    if !f.borrow().writable() {
        return Err(crate::why::inval());
    }
    ino.ready(vfs::Soon::Truncate(len as usize));
    // 足すだけのもの (chattr +a) は切りつめられない (Linux の do_ftruncate)。変えられないもの (+i) は下で
    let guard = ino.guard_flags();
    if guard & 0x20 != 0 {
        return Err(-vfs::EPERM);
    }
    writable_file(&f)?;
    // 中身の前の許し (fanotify の FAN_PRE_ACCESS: Linux の do_ftruncate の fsnotify_truncate_perm。口ではなくパスで)
    let p = inode_path(&f).map(|(_, p)| p).unwrap_or_default();
    vfs::notify::pre(&p, &ino, len as u64, 0)?;
    // LSM (security_file_truncate): 開いたときに覚えた許しで (landlock の TRUNCATE)
    crate::security::file_truncate(&f)?;
    lsm_file(PathOp::Truncate, &f)?;
    // 変えられないもの (chattr +i) は、前に開いた口からも切りつめられない (Linux の ext4_setattr)
    if guard & 0x10 != 0 {
        return Err(-vfs::EPERM);
    }
    // 伸ばすなら RLIMIT_FSIZE の中で (Linux の setattr_prepare の inode_newsize_ok)
    vfs::fsize_grow(&ino, len as u64)?;
    vfs::drop_privs(&ino)?;
    // ftruncate(2) は大きさが変わらなくても時刻 (mtime と ctime) を変える (Linux の do_truncate が ATTR_MTIME |
    // ATTR_CTIME を渡す。truncate(2) は渡さないので、tmpfs は大きさが変わらなければ変えない。ext4 は ext4_truncate が
    // いつも変える)
    let before = ino.meta().mtime;
    let cut = Cutting::truncate(&ino, len as usize);
    ino.truncate(len as usize)?;
    drop(cut);
    if ino.meta().mtime == before {
        ino.set_times(None, Some(crate::timer::stamp_ns()))?;
    }
    if let Kind::Inode(_, p) = &f.borrow().kind {
        inotify::change_event(&p.here(), &ino, inotify::IN_MODIFY);
    }
    Ok(0)
}

/// fallocate: mode 0 (場所を確保する) だけ。足りなければファイルを伸ばす (中身は 0、ページは使うときに)。
/// KEEP_SIZE (1) は何もしない。穴をあけるもの (PUNCH_HOLE など) はまだできない
pub fn fallocate(fd: u64, mode: u64, off: i64, len: i64) -> R {
    const EOPNOTSUPP: i64 = 95;
    const ENODEV: i64 = 19;
    const EFBIG: i64 = 27;
    const KEEP_SIZE: u32 = 0x01;
    const PUNCH_HOLE: u32 = 0x02;
    const COLLAPSE_RANGE: u32 = 0x08;
    const ZERO_RANGE: u32 = 0x10;
    const INSERT_RANGE: u32 = 0x20;
    const UNSHARE_RANGE: u32 = 0x40;
    const WRITE_ZEROES: u32 = 0x80;
    const MODE_MASK: u32 = PUNCH_HOLE | COLLAPSE_RANGE | ZERO_RANGE | INSERT_RANGE | UNSHARE_RANGE | WRITE_ZEROES;
    // Linux の順 (ksys_fallocate と vfs_fallocate): fd (O_PATH も EBADF)、範囲 (EINVAL)、mode の組 (EOPNOTSUPP。
    // PUNCH_HOLE は KEEP_SIZE といっしょだけ、COLLAPSE / INSERT / WRITE_ZEROES は KEEP_SIZE なしだけ)、書ける口か
    // (EBADF)、種類 (パイプは ESPIPE、ディレクトリは EISDIR、ほかのふつうのファイルでないものは ENODEV)、
    // 大きすぎ (EFBIG)、それからファイルシステム
    let f = file_of(fd)?;
    if f.borrow().flags & file::O_PATH != 0 {
        return Err(-EBADF);
    }
    if off < 0 || len <= 0 {
        return Err(crate::why::inval());
    }
    let mode = mode as u32;
    if mode & !(MODE_MASK | KEEP_SIZE) != 0 {
        return Err(-EOPNOTSUPP);
    }
    let ok = match mode & MODE_MASK {
        0 | UNSHARE_RANGE | ZERO_RANGE => true,
        PUNCH_HOLE => mode & KEEP_SIZE != 0,
        COLLAPSE_RANGE | INSERT_RANGE | WRITE_ZEROES => mode & KEEP_SIZE == 0,
        _ => false,
    };
    if !ok {
        return Err(-EOPNOTSUPP);
    }
    if !f.borrow().writable() {
        return Err(-EBADF);
    }
    // 足すだけのもの (chattr +a) は場所をとるだけ、変えられないもの (+i) は何も (Linux の vfs_fallocate)
    let i = match &f.borrow().kind {
        Kind::Inode(i, _) => Some(i.clone()),
        _ => None,
    };
    let guard = i.map_or(0, |i| proc::io_restart(|| i.guard_flags()));
    if (mode & !KEEP_SIZE != 0 && guard & 0x20 != 0) || guard & 0x10 != 0 {
        return Err(-vfs::EPERM);
    }
    match f.borrow().stat().mode & S_IFMT {
        vfs::S_IFIFO => return Err(-file::ESPIPE),
        vfs::S_IFDIR => return Err(-EISDIR),
        vfs::S_IFREG => {}
        _ => return Err(-ENODEV),
    }
    let end = off.checked_add(len).ok_or(-EFBIG)?;
    let ino = inode_in(&f)?;
    if end as u64 > ino.max_bytes() {
        return Err(-EFBIG);
    }
    writable_file(&f)?;
    // 伸ばすなら RLIMIT_FSIZE の中で (Linux の ext4_fallocate と shmem_fallocate の inode_newsize_ok)
    if mode & KEEP_SIZE == 0 {
        vfs::fsize_grow(&ino, end as u64)?;
    }
    let (from, n) = (off as usize, len as usize);
    ino.ready(if mode & (PUNCH_HOLE | ZERO_RANGE) != 0 { vfs::Soon::Punch(from, n) } else { vfs::Soon::Write(Some(from), n) });
    let _cut = Cutting::punch(&ino, mode, from, n);
    ino.fallocate(mode, off as u64, len as u64, &|| vfs::drop_privs(&ino))?;
    Ok(0)
}

/// 写しているファイルの off から len を穴に (MADV_REMOVE。Linux の madvise_remove の vfs_fallocate)
pub fn punch(ino: &InodeRef, off: usize, len: usize) -> Result<(), i64> {
    const PUNCH_HOLE_KEEP_SIZE: u32 = 0x03;
    // 足すだけのもの (chattr +a) と変えられないもの (+i)
    if proc::io_restart(|| ino.guard_flags()) & 0x30 != 0 {
        return Err(-vfs::EPERM);
    }
    ino.ready(vfs::Soon::Punch(off, len));
    let _cut = Cutting::punch(ino, PUNCH_HOLE_KEEP_SIZE, off, len);
    ino.fallocate(PUNCH_HOLE_KEEP_SIZE, off as u64, len as u64, &|| vfs::drop_privs(ino))
}

pub fn truncate(pathp: usize, len: i64) -> R {
    if len < 0 {
        return Err(crate::why::inval());
    }
    let path = user_str(pathp)?;
    let (full, ino) = vfs::lookup(&proc::current().files().cwd(), &path, true)?;
    let at = Spot::new(full);
    // Linux の vfs_truncate の順: ディレクトリは EISDIR、ほかのふつうのファイルでないものは EINVAL、読むだけの
    // マウントなら EROFS、書けなければ EACCES、それから砂場
    match ino.meta().mode & S_IFMT {
        vfs::S_IFDIR => return Err(-EISDIR),
        vfs::S_IFREG => {}
        _ => return Err(crate::why::inval()),
    }
    let full = at.here();
    vfs::check_writable(&full)?;
    ino.ready(vfs::Soon::Truncate(len as usize));
    // 変えられないもの (chattr +i) は許可を見る前に、足すだけのもの (+a) は許可のあとで EPERM (Linux の vfs_truncate)
    let guard = ino.guard_flags();
    if guard & 0x10 != 0 {
        return Err(-vfs::EPERM);
    }
    cred::current().check(&ino.meta(), PW)?;
    // 中身の前の許し (fanotify の FAN_PRE_ACCESS: Linux の vfs_truncate の fsnotify_truncate_perm)
    vfs::notify::pre(&full, &ino, len as u64, 0)?;
    if guard & 0x20 != 0 {
        return Err(-vfs::EPERM);
    }
    // 動かしているプログラムは切りつめられない (Linux の vfs_truncate の get_write_access)
    if proc::executing(ino.id()) {
        return Err(-ETXTBSY);
    }
    // リースをこわす (Linux の vfs_truncate の break_lease: 書く口と同じ)。切りつめ終わるまで、書く口として数える
    let _opening = file::Opening::new(ino.id(), true);
    if file::LEASES.load(core::sync::atomic::Ordering::Relaxed) != 0 {
        file::locks().break_lease(ino.id(), true, false)?;
    }
    crate::security::path_truncate(&full, ino.meta().uid)?;
    vfs::fsize_grow(&ino, len as u64)?;
    vfs::drop_privs(&ino)?;
    let cut = Cutting::truncate(&ino, len as usize);
    ino.truncate(len as usize)?;
    drop(cut);
    // Linux の fsnotify_change: 入っているディレクトリにも (名前つき)
    let p = notify_parent(&full);
    inotify::dentry(p.as_ref().map(|(d, n)| (d, n.as_str())), &ino, inotify::IN_MODIFY);
    Ok(0)
}

/// 名前や属性を変える前に、ino の delegation (F_SETDELEG) をこわし、持ち主が外すまで待つ (Linux の try_break_deleg と
/// break_deleg_wait: ディレクトリなら中に作る・消す・名前を変える、ファイルなら消す・名前を変える・link・属性)。
/// リースがどこにもなければ何もしない。待ったなら、そのあいだに名前も持ち主も変わったかもしれないので、頭からやりなおす (Linux の
/// retry_deleg)
fn break_deleg(ino: &InodeRef) -> Result<(), i64> {
    if file::LEASES.load(core::sync::atomic::Ordering::Relaxed) == 0 {
        return Ok(());
    }
    let n = slept();
    file::locks().break_deleg(ino.id())?;
    if slept() == n { Ok(()) } else { Err(-vfs::ERESTART) }
}

/// 持ち主か root だけ。グループに入っていなければ setgid は落とす
fn chmod(ino: &InodeRef, mode: u64) -> R {
    ino.ready(vfs::Soon::Attr);
    may_setattr(ino)?;
    let c = cred::current();
    let m = ino.meta();
    if !c.owns(&m) {
        return Err(-cred::EPERM);
    }
    let mut mode = mode as u32;
    if !c.in_group(m.gid) && !c.capable(cred::CAP_FSETID) {
        mode &= !cred::S_ISGID;
    }
    break_deleg(ino)?;
    ino.set_mode(mode)?;
    Ok(0)
}

pub fn fchmod(fd: u64, mode: u64) -> R {
    let f = file_of(fd)?;
    if f.borrow().flags & file::O_PATH != 0 {
        return Err(-EBADF);
    }
    chmod_file(&f, mode)
}

/// 開いているもの (fchmodat2 の AT_EMPTY_PATH なら、O_PATH の口でも) の許可
fn chmod_file(f: &FileRef, mode: u64) -> R {
    // ソケット: 持ち主か root (Linux の sockfs の inode。bind で作るファイルの許可にもなる)
    if let Some(r) = ops_of(f).and_then(|o| o.chmod(mode as u32)) {
        return r;
    }
    // パイプ: 持ち主か root が、fstat に見える許可を変えられる (Linux の pipefs の inode)。名前つきのパイプ (FIFO) は
    // そのファイルシステムの inode を (下で)
    if let Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) = &f.borrow().kind
        && f.borrow().fifo.is_none()
    {
        use core::sync::atomic::Ordering::Relaxed;
        let c = cred::current();
        if c.fsuid != p.uid.load(Relaxed) && !c.capable(cred::CAP_FOWNER) {
            return Err(-cred::EPERM);
        }
        p.perm.store(mode as u32 & 0o7777, Relaxed);
        return Ok(0);
    }
    // 名前のない inode (inotify、eventfd ...: Linux の anon_inode_setattr と pidfs_setattr)
    if f.borrow().anon() {
        return Err(-vfs::EOPNOTSUPP);
    }
    writable_file(f)?;
    lsm_file(PathOp::Chmod, f)?;
    chmod(&inode_in(f)?, mode)?;
    attrib_file(f);
    Ok(0)
}

pub fn fchmodat(dirfd: i64, pathp: usize, mode: u64) -> R {
    fchmodat2(dirfd, pathp, mode, 0)
}

/// fchmodat2 (Linux 6.6): fchmodat にフラグ。AT_SYMLINK_NOFOLLOW でリンクそのものは変えられない (EOPNOTSUPP。
/// Linux もリンクの許可は持たない)、AT_EMPTY_PATH なら dirfd そのもの
pub fn fchmodat2(dirfd: i64, pathp: usize, mode: u64, flags: u64) -> R {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(crate::why::inval());
    }
    let path = user_str(pathp)?;
    if path.is_empty() && flags & AT_EMPTY_PATH != 0 && dirfd != AT_FDCWD {
        return chmod_file(&file_of(dirfd as u64)?, mode);
    }
    // Linux の chmod_common の順: 読むだけのマウント、LSM、それからリンク (notify_change)
    let (at, ino) = target(dirfd, &path, flags)?;
    vfs::check_writable(&at.here())?;
    lsm_on(PathOp::Chmod, &at.here(), &ino)?;
    if ino.meta().mode & S_IFMT == vfs::S_IFLNK {
        return Err(-vfs::EOPNOTSUPP);
    }
    chmod(&ino, mode)?;
    attrib(Some(&at.here()), &ino);
    Ok(0)
}

/// 属性が変わった (inotify の IN_ATTRIB): Linux と同じく、入っているディレクトリ (名前つき)、それからそのもの。full は
/// 変える前にたどったパス
fn attrib(full: Option<&str>, ino: &InodeRef) {
    changed(full, ino, inotify::IN_ATTRIB);
}

/// 名前のあるものが変わった (Linux の fsnotify_change。mask は IN_ATTRIB か、時刻の片方だけなら IN_ACCESS か IN_MODIFY)
fn changed(full: Option<&str>, ino: &InodeRef, mask: u32) {
    if let Some(full) = full
        && inotify::active()
    {
        let isdir = if ino.meta().is_dir() { inotify::IN_ISDIR } else { 0 };
        let parent = notify_parent(full);
        inotify::dentry(parent.as_ref().map(|(d, n)| (d, n.as_str())), ino, mask | isdir);
    }
}

/// 知らせのための、パス (先頭 / はあってもなくても) の入っているディレクトリと名前。見張る人がいないときと根は None
fn notify_parent(full: &str) -> Option<(InodeRef, String)> {
    if !inotify::active() {
        return None;
    }
    vfs::parent_of("", full.trim_start_matches('/')).ok().filter(|(_, n)| !n.is_empty())
}

fn attrib_file(f: &FileRef) {
    if inotify::active()
        && let Some((ino, p)) = f.borrow().node()
    {
        attrib(Some(&p.here()), ino);
    }
}

fn id_arg(v: u64) -> Option<u32> {
    (v as u32 != u32::MAX).then_some(v as u32)
}

/// chown で変えたあとの mode (Linux の chown_common と setattr_prepare): CAP_CHOWN がなければ、uid は持ち主が自分の
/// ままにするだけ、gid は持ち主が自分の入っているグループへだけ (EPERM)。ディレクトリでなければ、だれが変えても (変えなくても)
/// setuid を落とし、setgid はグループが実行できるか、変える人がそのグループでも CAP_FSETID もなければ落とす。落とすのも
/// mode を変えることなので、持ち主か CAP_FOWNER だけ (EPERM)。ケーパビリティを見る順も Linux と同じ。capability は
/// ユーザーの namespace の中なら、ファイルの持ち主と組がそこに写っているときだけ (capable_wrt_inode_uidgid)
fn chown_mode(c: &Cred, (cur_uid, cur_gid, mode): (u32, u32, u32), uid: Option<u32>, gid: Option<u32>) -> Result<u32, i64> {
    let dir = mode & S_IFMT == vfs::S_IFDIR;
    let mut kill = cred::S_ISUID;
    let wrt = |cap: u32| c.capable_wrt_ids(cur_uid, cur_gid, cap);
    if !dir && mode & cred::S_ISGID != 0 && (mode & 0o010 != 0 || !(c.in_group(cur_gid) || wrt(cred::CAP_FSETID))) {
        kill |= cred::S_ISGID;
    }
    let own = c.fsuid == cur_uid;
    if uid.is_some_and(|u| !(own && u == cur_uid) && !wrt(cred::CAP_CHOWN)) {
        return Err(-cred::EPERM);
    }
    if gid.is_some_and(|g| !(own && (g == cur_gid || c.in_group(g))) && !wrt(cred::CAP_CHOWN)) {
        return Err(-cred::EPERM);
    }
    if dir {
        return Ok(mode);
    }
    if mode & kill != 0 && !own && !wrt(cred::CAP_FOWNER) {
        return Err(-cred::EPERM);
    }
    Ok(mode & !kill)
}

/// ユーザーの namespace の中なら、中の番号を外の番号に (地図になければ EINVAL)。-1 は None
fn chown_ids(uid: u64, gid: u64) -> Result<(Option<u32>, Option<u32>), i64> {
    let uid = id_arg(uid).map(crate::ns::take_uid).transpose()?;
    let gid = id_arg(gid).map(crate::ns::take_gid).transpose()?;
    Ok((uid, gid))
}

/// 答えは、知らせる (IN_ATTRIB) ものがあるか: Linux の fsnotify_change は ATTR_UID か ATTR_GID (同じ id にしても) か
/// ATTR_MODE (setuid と setgid を落とした) だけを知らせる (-1, -1 で何も落とさなければ、時刻 ctime だけで知らせない)
fn chown(ino: &InodeRef, uid: u64, gid: u64) -> Result<bool, i64> {
    ino.ready(vfs::Soon::Attr);
    may_setattr(ino)?;
    let c = cred::current();
    let m = ino.meta();
    let (uid, gid) = chown_ids(uid, gid)?;
    let mode = chown_mode(&c, (m.uid, m.gid, m.mode), uid, gid)?;
    break_deleg(ino)?;
    // ディレクトリでなければ、ファイルの capability は消える (Linux の chown_common の ATTR_KILL_PRIV: id を変えなくても)
    if m.mode & S_IFMT != vfs::S_IFDIR {
        vfs::kill_fcaps(ino)?;
    }
    if uid.is_some() || gid.is_some() {
        ino.set_owner(uid, gid)?;
    }
    if mode != m.mode {
        ino.set_mode(mode & 0o7777)?;
    }
    Ok(uid.is_some() || gid.is_some() || mode != m.mode)
}

/// 開いているもの (ファイルとパイプ。パイプは pipefs の inode の持ち主を変える)
fn chown_file(f: &FileRef, uid: u64, gid: u64) -> R {
    use core::sync::atomic::Ordering::Relaxed;
    if let Some(u) = SockFs::of(f) {
        let (uid, gid) = chown_ids(uid, gid)?;
        let (cu, cg, cm) = u.owner_mode();
        let mode = chown_mode(&cred::current(), (cu, cg, vfs::S_IFSOCK | cm), uid, gid)?;
        u.set_owner_mode(uid, gid, mode);
        return Ok(0);
    }
    if let Some(p) = pipe_in(f).filter(|_| f.borrow().fifo.is_none()) {
        let (uid, gid) = chown_ids(uid, gid)?;
        let cur = (p.uid.load(Relaxed), p.gid.load(Relaxed), vfs::S_IFIFO | p.perm.load(Relaxed));
        let mode = chown_mode(&cred::current(), cur, uid, gid)?;
        if let Some(u) = uid {
            p.uid.store(u, Relaxed);
        }
        if let Some(g) = gid {
            p.gid.store(g, Relaxed);
        }
        p.perm.store(mode & 0o7777, Relaxed);
        p.ctime.store(crate::timer::stamp_ns(), Relaxed);
        return Ok(0);
    }
    // 名前のない inode (Linux の anon_inode_setattr と pidfs_setattr: -1, -1 でも)。uid と gid の形は先に見る
    if f.borrow().anon() {
        chown_ids(uid, gid)?;
        return Err(-vfs::EOPNOTSUPP);
    }
    writable_file(f)?;
    lsm_file(PathOp::Chown, f)?;
    if chown(&inode_in(f)?, uid, gid)? {
        attrib_file(f);
    }
    Ok(0)
}

/// O_PATH の fd は EBADF (fchownat の AT_EMPTY_PATH ならよい: パスでたどる)
pub fn fchown(fd: u64, uid: u64, gid: u64) -> R {
    let f = file_of(fd)?;
    if f.borrow().flags & file::O_PATH != 0 {
        return Err(-EBADF);
    }
    chown_file(&f, uid, gid)
}

pub fn fchownat(dirfd: i64, pathp: usize, uid: u64, gid: u64, flags: u64) -> R {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(crate::why::inval());
    }
    let path = user_str(pathp)?;
    if path.is_empty() && flags & AT_EMPTY_PATH != 0 && dirfd != AT_FDCWD {
        return chown_file(&file_of(dirfd as u64)?, uid, gid);
    }
    let (at, ino) = target(dirfd, &path, flags)?;
    vfs::check_writable(&at.here())?;
    lsm_on(PathOp::Chown, &at.here(), &ino)?;
    if chown(&ino, uid, gid)? {
        attrib(Some(&at.here()), &ino);
    }
    Ok(0)
}

pub fn utimensat(dirfd: i64, pathp: usize, times: usize, flags: u64) -> R {
    // Linux の utimensat の順: 時刻を写し、fd (パスが NULL) ならフラグは 0 だけ、パスなら AT_SYMLINK_NOFOLLOW と
    // AT_EMPTY_PATH だけ (EINVAL)。たどってから ns のまちがい (EINVAL。vfs_utimes)、読むだけのマウント (EROFS)、許可
    let t = if times == 0 {
        None
    } else {
        let mut b = [0u8; 32];
        proc::current().pt().copy_in(&mut b, times).ok_or(-EFAULT)?;
        let w = |i: usize| i64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
        Some([(w(0), w(1)), (w(2), w(3))])
    };
    utimens(dirfd, pathp, t, flags)
}

/// utimensat を、写してきた時刻 (秒、ns) 2 つで (None はいま)
pub fn utimens(dirfd: i64, pathp: usize, t: Option<[(i64, i64); 2]>, flags: u64) -> R {
    const UTIME_NOW: i64 = (1 << 30) - 1;
    const UTIME_OMIT: i64 = (1 << 30) - 2;
    // aios がえらんだちがい (utimensat-omit): どちらも OMIT でも、フラグと fd とパスはほかのときと同じにしらべる
    // (ないファイルは ENOENT、閉じた fd は EBADF。POSIX)。変えるものはないので、たどれたら許可や読むだけのマウントは
    // 見ずに 0。Linux はパスも見ずに 0 を返す (ないファイルでも)。doc/linux.md の「aios がえらんだちがい」
    let omit = t.is_some_and(|t| t[0].1 == UTIME_OMIT && t[1].1 == UTIME_OMIT);
    let null_fd = pathp == 0 && dirfd != AT_FDCWD;
    if null_fd && flags != 0 {
        return Err(crate::why::inval());
    }
    if !null_fd && flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(crate::why::inval());
    }
    let path = if null_fd { String::new() } else { user_str(pathp)? };
    // 空のパスで AT_EMPTY_PATH なら、パスでたどる fd (O_PATH でもよい)
    let by_fd = null_fd || (path.is_empty() && flags & AT_EMPTY_PATH != 0 && dirfd != AT_FDCWD);
    let (at, ino) = if by_fd {
        let f = file_of(dirfd as u64)?;
        if null_fd && f.borrow().flags & file::O_PATH != 0 {
            return Err(-EBADF);
        }
        if omit {
            return Ok(0);
        }
        // パイプとソケット (pipefs と sockfs の inode): 持ち主と許可は fstat に見せるもの。名前つきのパイプ (FIFO) は
        // そのファイルシステムの inode
        let pipe = pipe_in(&f).filter(|_| f.borrow().fifo.is_none());
        let sock = SockFs::of(&f);
        let owner = if let Some(p) = &pipe {
            use core::sync::atomic::Ordering::Relaxed;
            Some((vfs::S_IFIFO | p.perm.load(Relaxed), p.uid.load(Relaxed), p.gid.load(Relaxed)))
        } else {
            sock.as_ref().map(|u| {
                let (uid, gid, mode) = u.owner_mode();
                (vfs::S_IFSOCK | mode, uid, gid)
            })
        };
        // 名前のない inode (Linux の anon_inode_setattr と pidfs_setattr): いまの時刻にするだけなら、持ち主か書ける
        // ことを先に見る (may_setattr の ATTR_TOUCH)
        if f.borrow().anon() {
            let ns_ok = |ns: i64| ns == UTIME_NOW || ns == UTIME_OMIT || (0..1_000_000_000).contains(&ns);
            if t.is_some_and(|t| !ns_ok(t[0].1) || !ns_ok(t[1].1)) {
                return Err(crate::why::inval());
            }
            let s = f.borrow().stat();
            let mut m = vfs::Meta::default();
            (m.mode, m.uid, m.gid) = (s.mode, s.uid, s.gid);
            let c = cred::current();
            let touch = t.is_none_or(|t| t[0].1 == UTIME_NOW && t[1].1 == UTIME_NOW);
            if touch && !c.owns(&m) && !c.may(&m, PW, false) {
                return Err(-cred::EACCES);
            }
            return Err(-vfs::EOPNOTSUPP);
        }
        if let Some((mode, uid, gid)) = owner {
            use core::sync::atomic::Ordering::Relaxed;
            let ns_ok = |ns: i64| ns == UTIME_NOW || ns == UTIME_OMIT || (0..1_000_000_000).contains(&ns);
            if t.is_some_and(|t| !ns_ok(t[0].1) || !ns_ok(t[1].1)) {
                return Err(crate::why::inval());
            }
            let c = cred::current();
            let m = vfs::Meta { ino: 0, mode, nlink: 1, uid, gid, size: 0, rdev: 0, blocks: 0, mtime: 0, ctime: 0, atime: 0, btime: None };
            let touch = t.is_none_or(|t| t[0].1 == UTIME_NOW && t[1].1 == UTIME_NOW);
            if !c.owns(&m) {
                if !touch {
                    return Err(-cred::EPERM);
                }
                if !c.may(&m, PW, false) {
                    return Err(-cred::EACCES);
                }
            }
            let now = crate::timer::stamp_ns();
            let mtime = match t.map(|t| t[1]) {
                Some((_, UTIME_OMIT)) => None,
                None | Some((_, UTIME_NOW)) => Some(now),
                Some((sec, ns)) => Some((sec.max(0) as u64).saturating_mul(1_000_000_000).saturating_add(ns as u64)),
            };
            if let Some(p) = &pipe {
                if let Some(m) = mtime {
                    p.mtime.store(m, Relaxed);
                }
                p.ctime.store(now, Relaxed);
            } else if let Some(u) = &sock {
                u.touch(mtime);
            }
            return Ok(0);
        }
        let b = f.borrow();
        match b.node() {
            Some((i, p)) => (p.clone(), i.clone()),
            None => return Ok(0),
        }
    } else {
        let found = target(dirfd, &path, flags)?;
        if omit {
            return Ok(0);
        }
        found
    };
    let ns_ok = |ns: i64| ns == UTIME_NOW || ns == UTIME_OMIT || (0..1_000_000_000).contains(&ns);
    if t.is_some_and(|t| !ns_ok(t[0].1) || !ns_ok(t[1].1)) {
        return Err(crate::why::inval());
    }
    vfs::check_writable(&at.here())?;
    ino.ready(vfs::Soon::Attr);
    // 変えられないもの (chattr +i) は何も、足すだけのもの (+a) は時刻を決めて変えるのが EPERM (Linux の notify_change)
    let set = t.is_some_and(|t| t.iter().any(|x| x.1 != UTIME_NOW && x.1 != UTIME_OMIT));
    let guard = ino.guard_flags();
    if guard & 0x10 != 0 || (set && guard & 0x20 != 0) {
        return Err(-cred::EPERM);
    }
    // 許可: いまにするだけ (NULL か {NOW, NOW}) なら持ち主か書ける人 (EACCES)、ほかは持ち主か root (EPERM)
    let c = cred::current();
    let m = ino.meta();
    let touch = t.is_none_or(|t| t[0].1 == UTIME_NOW && t[1].1 == UTIME_NOW);
    if !c.owns(&m) {
        if !touch {
            return Err(-cred::EPERM);
        }
        if !c.may(&m, PW, false) {
            return Err(-cred::EACCES);
        }
    }
    let now = crate::timer::stamp_ns();
    let when = |i: usize| match t {
        None => Some(now),
        Some(t) => match t[i] {
            (_, UTIME_OMIT) => None,
            (_, UTIME_NOW) => Some(now),
            (sec, ns) => Some((sec.max(0) as u64).saturating_mul(1_000_000_000).saturating_add(ns as u64)),
        },
    };
    break_deleg(&ino)?;
    ino.set_times(when(0), when(1))?;
    // 知らせ (Linux の fsnotify_change): 両方の時刻なら IN_ATTRIB、atime だけなら IN_ACCESS、mtime だけなら IN_MODIFY
    let mask = match t.map(|t| (t[0].1 != UTIME_OMIT, t[1].1 != UTIME_OMIT)) {
        Some((true, false)) => inotify::IN_ACCESS,
        Some((false, true)) => inotify::IN_MODIFY,
        _ => inotify::IN_ATTRIB,
    };
    changed(Some(&at.here()), &ino, mask);
    Ok(0)
}

pub fn statfs(pathp: usize, buf: usize) -> R {
    let path = user_str(pathp)?;
    if let Some(f) = fd_link(AT_FDCWD, &path) {
        return statfs_of(&f, buf);
    }
    let (full, ino) = at_full(AT_FDCWD, &path, 0)?;
    statfs_out(vfs::statfs(&ino)?, vfs::mount_st(&full), buf)
}

pub fn fstatfs(fd: u64, buf: usize) -> R {
    statfs_of(&file_of(fd)?, buf)
}

fn statfs_of(f: &FileRef, buf: usize) -> R {
    // マウントの表にいないもの (パイプ、ソケット、memfd など) は、マウントの印なし
    let (own, dev, node) = {
        let f = f.borrow();
        let node = f.node().map(|(i, p)| (i.clone(), if p.mnt() != 0 { vfs::mount_st(&p.here()) } else { vfs::ST_VALID }));
        (f.own_fs(), if node.is_none() { f.stat().dev } else { 0 }, node)
    };
    if let Some(magic) = own {
        let mut b = crate::tmpfs::statfs_bytes(magic, 4096, 0, 0, 0, 0);
        b[56..64].copy_from_slice(&dev.to_le_bytes());
        return statfs_out(b, vfs::ST_VALID, buf);
    }
    let (ino, st) = node.unwrap_or_else(|| (vfs::root(), vfs::ST_VALID));
    statfs_out(vfs::statfs(&ino)?, st, buf)
}

/// st は f_flags (vfs::mount_st)
fn statfs_out(mut b: [u8; 120], st: u64, buf: usize) -> R {
    b[80..88].copy_from_slice(&st.to_le_bytes());
    out(buf, &b)?;
    Ok(0)
}

pub fn dup(fd: u64) -> R {
    let f = file_of(fd)?;
    let n = proc::current().files().add(f, false, 0)?;
    Ok(n as i64)
}

pub fn dup3(old: u64, new: u64, flags: u64) -> R {
    // Linux と同じ順: フラグ (O_CLOEXEC だけ)、同じ fd、新しい fd の大きさ、それから古い fd
    if flags & !O_CLOEXEC != 0 || old == new {
        return Err(crate::why::inval());
    }
    let new = new as usize;
    if new >= proc::current().files().nofile {
        return Err(-EBADF);
    }
    let f = file_of(old)?;
    let prev = proc::current().files().get(new as u64).cloned();
    proc::current().files().put_at(new, f, flags & O_CLOEXEC != 0)?;
    // 閉じたものの FLUSH (答えは見ない: Linux の do_dup2)
    let _ = flush_closed(prev.as_ref());
    Ok(new as i64)
}

pub fn fcntl(fd: u64, cmd: u64, arg: u64) -> R {
    let p = proc::current().files();
    let entry = p.fds.get_mut(fd as usize).and_then(|f| f.as_mut()).ok_or(-EBADF)?;
    // 開いたファイルは写しで: ユーザーのメモリを写すあいだに、ほかのスレッドが fd の表を動かすことがある
    let file = entry.file.clone();
    // O_PATH の fd にできるのは、写す、FD_CLOEXEC、F_GETFL、たずねるもの だけ (Linux の check_fcntl_cmd)
    if file.borrow().flags & file::O_PATH != 0 && !matches!(cmd, F_DUPFD | F_DUPFD_CLOEXEC | F_GETFD | F_SETFD | F_GETFL | F_DUPFD_QUERY | F_CREATED_QUERY) {
        return Err(-EBADF);
    }
    match cmd {
        F_DUPFD | F_DUPFD_CLOEXEC => {
            // Linux の f_dupfd: 上限より先からなら EINVAL
            if arg as u32 as usize >= p.nofile {
                return Err(crate::why::inval());
            }
            let f = file.clone();
            let n = p.add(f, cmd == F_DUPFD_CLOEXEC, arg as u32 as usize)?;
            Ok(n as i64)
        }
        F_GETFD => Ok(if entry.cloexec { FD_CLOEXEC as i64 } else { 0 }),
        F_SETFD => {
            entry.cloexec = arg & FD_CLOEXEC != 0;
            Ok(0)
        }
        F_GETFL => Ok(file.borrow().linux_flags() as i64),
        F_SETFL => {
            // 変えられるのは O_APPEND、O_NONBLOCK、O_DIRECT、O_NOATIME (Linux の SETFL_MASK) と O_DSYNC、O_SYNC。
            // O_NOATIME をつけるのは持ち主か root だけ (EPERM)、O_DIRECT はふつうのファイルとパイプだけ (EINVAL。setfl)。
            // aios がえらんだちがい (setfl-sync): O_DSYNC と O_SYNC も変えられる (write_sync が見る)。POSIX ではファイルの状態の
            // フラグで F_SETFL で変えられるが、Linux は黙って無視する (F_GETFL にも出ず、同期したつもりの書きこみが同期しない)
            use crate::arch::abi::O_DIRECT;
            const O_NOATIME: u32 = 0o1000000;
            const O_SYNC: u32 = 0o4010000;
            const MASK: u32 = file::O_APPEND | O_NONBLOCK | O_DIRECT | O_NOATIME | O_SYNC;
            let arg = arg as u32;
            let mut f = file.borrow_mut();
            // 足すだけのもの (chattr +a) の O_APPEND は変えられない (Linux の setfl)
            if (arg ^ f.flags) & file::O_APPEND != 0
                && let Kind::Inode(i, _) = &f.kind
                && i.append_only()
            {
                return Err(-cred::EPERM);
            }
            let (owner, odirect) = match &f.kind {
                // memfd は、開いたのでないので (Linux の __shmem_file_setup) だめ。/proc/self/fd から開きなおせば、よい
                Kind::Inode(i, p) => (Some(i.meta().uid), i.holds_data() && i.meta().mode & S_IFMT == vfs::S_IFREG && !p.text().starts_with("memfd:")),
                Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) => (Some(p.uid.load(core::sync::atomic::Ordering::Relaxed)), true),
                // ソケット (FileOps::owner)
                Kind::Ops(o) if o.owner().is_some() => (o.owner(), false),
                Kind::Ops(o) if o.bdev().is_some() => (None, true),
                // eventfd などの名前のない inode は root のもの
                _ => (None, false),
            };
            let c = cred::current();
            if arg & O_NOATIME != 0 && f.flags & O_NOATIME == 0 && owner != Some(c.fsuid) && !c.capable(cred::CAP_FOWNER) {
                return Err(-cred::EPERM);
            }
            if arg & O_DIRECT != 0 && !odirect {
                return Err(crate::why::inval());
            }
            // O_ASYNC は fasync のあるもの (パイプ、ソケット、inotify ...) だけが、表に入れて印をつける (fasync.rs。Linux
            // の f_op->fasync。ないものは何もしない)
            if (arg ^ f.flags) & crate::fasync::FASYNC != 0 {
                drop(f);
                crate::fasync::toggle(fd as i32, &file, arg & crate::fasync::FASYNC != 0);
                f = file.borrow_mut();
            }
            f.flags = (f.flags & !MASK) | (arg & MASK);
            // パイプの小包モード (Linux の is_packetized)
            if arg & O_DIRECT != 0
                && let Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) = &f.kind
            {
                p.borrow_mut().packets = true;
            }
            if let Kind::Ops(o) = &f.kind {
                o.set_nonblock(arg as u32 & O_NONBLOCK != 0);
            }
            Ok(0)
        }
        // 持ち主と、知らせるシグナル (fasync.rs)。F_GETOWN のグループは負 (-4095 より上なら libc はエラーと思う: Linux と同じ)
        F_SETOWN => crate::fasync::setown(&file, arg as i32),
        F_GETOWN => Ok(crate::fasync::getown(&file)),
        F_SETOWN_EX => {
            let mut b = [0u8; 8];
            proc::current().pt().copy_in(&mut b, arg as usize).ok_or(-EFAULT)?;
            let w = |o: usize| i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
            crate::fasync::setown_ex(&file, w(0), w(4))
        }
        F_GETOWN_EX => {
            let (t, pid) = crate::fasync::getown_ex(&file);
            let mut b = [0u8; 8];
            b[..4].copy_from_slice(&t.to_le_bytes());
            b[4..].copy_from_slice(&pid.to_le_bytes());
            out(arg as usize, &b)?;
            Ok(0)
        }
        F_GETOWNER_UIDS => {
            let (u, e) = crate::fasync::owner_uids(&file);
            let mut b = [0u8; 8];
            b[..4].copy_from_slice(&u.to_le_bytes());
            b[4..].copy_from_slice(&e.to_le_bytes());
            out(arg as usize, &b)?;
            Ok(0)
        }
        F_SETSIG => crate::fasync::setsig(&file, arg as i32),
        F_GETSIG => Ok(crate::fasync::getsig(&file)),
        // arg の fd が同じ開いたファイルか (dup したものか)
        F_DUPFD_QUERY => {
            let me = file.clone();
            let other = p.fds.get(arg as i32 as usize).and_then(|f| f.as_ref()).ok_or(-EBADF)?;
            Ok(alloc::rc::Rc::ptr_eq(&me, &other.file) as i64)
        }
        F_CREATED_QUERY => Ok(file.borrow().created as i64),
        // リース (locks.rs: Linux の fcntl_setlease、fcntl_getlease)
        F_SETLEASE => file::locks().setlease(fd as i32, &file, arg as i32 as i64, false),
        F_GETLEASE => Ok(file::locks().getlease(&file, false)),
        // dnotify (inotify.rs: Linux の fcntl_dirnotify)
        F_NOTIFY => {
            let f = file.clone();
            crate::vfs::notify::dirnotify(fd as i32, &f, p as *const proc::Files as usize, arg as u32)
        }
        // struct delegation { d_flags、d_type、__pad }: d_flags と __pad は 0 (Linux の fcntl_setdeleg、fcntl_getdeleg)
        F_GETDELEG | F_SETDELEG => {
            let mut b = [0u8; 8];
            proc::current().pt().copy_in(&mut b, arg as usize).ok_or(-EFAULT)?;
            if b[..4] != [0; 4] || b[6..8] != [0; 2] {
                return Err(crate::why::inval());
            }
            let f = file.clone();
            if cmd == F_SETDELEG {
                return file::locks().setlease(fd as i32, &f, u16::from_le_bytes([b[4], b[5]]) as i16 as i64, true);
            }
            let t = file::locks().getlease(&f, true) as u16;
            b[4..6].copy_from_slice(&t.to_le_bytes());
            out(arg as usize, &b)?;
            Ok(0)
        }
        // 書き込みの寿命の見こみ (Linux の inode->i_write_hint: 中だけで覚える)。たしかめる順は Linux の
        // fcntl_set_rw_hint: 変えられない印 (+i)、持ち主か CAP_FOWNER (EPERM)、読む (EFAULT)、値 (EINVAL)
        F_GET_RW_HINT => {
            let h = rw_hint(&file.borrow());
            out(arg as usize, &h.to_le_bytes())?;
            Ok(0)
        }
        F_SET_RW_HINT => {
            // 写すあいだは借りない (フォルトで眠ることがある)
            let st = {
                let f = file.borrow();
                if let Kind::Inode(i, _) = &f.kind
                    && i.immutable()
                {
                    return Err(-cred::EPERM);
                }
                f.stat()
            };
            let c = cred::current();
            if st.uid != c.fsuid && !c.capable(cred::CAP_FOWNER) {
                return Err(-cred::EPERM);
            }
            let mut b = [0u8; 8];
            proc::current().pt().copy_in(&mut b, arg as usize).ok_or(-EFAULT)?;
            let h = u64::from_le_bytes(b);
            if h > 5 {
                return Err(crate::why::inval());
            }
            if h == 0 {
                RW_HINTS.get().remove(&(st.dev, st.ino));
            } else {
                RW_HINTS.get().insert((st.dev, st.ino), h);
            }
            Ok(0)
        }
        // memfd の封 (seal)。memfd でなければ EINVAL
        F_GET_SEALS | F_ADD_SEALS => {
            let f = file.borrow();
            let Kind::Inode(ino, _) = &f.kind else { return Err(crate::why::inval()) };
            if cmd == F_GET_SEALS {
                return ino.seals().map(|s| s as i64).ok_or_else(|| crate::why::inval());
            }
            if f.flags & file::O_ACCMODE == file::O_RDONLY {
                return Err(-cred::EPERM);
            }
            ino.add_seals(arg as u32)?;
            Ok(0)
        }
        // POSIX のレコードロック (F_GETLK / F_SETLK / F_SETLKW) と OFD ロック (36〜38): locks.rs
        5..=7 | 36..=38 => {
            let f = file.clone();
            let files = p as *const proc::Files as usize;
            // LSM (file_lock。AppArmor): F_SETLK* と F_OFD_SETLK* は k、書くロック (F_WRLCK) は w も
            if crate::security::path_mediated() && !matches!(cmd, 5 | 36) {
                let mut t = [0u8; 2];
                proc::current().pt().copy_in(&mut t, arg as usize).ok_or(-EFAULT)?;
                lsm_file(PathOp::Lock { write: i16::from_le_bytes(t) == 1 }, &f)?;
            }
            file::locks().fcntl(&f, files, cmd, arg as usize)
        }
        F_GETPIPE_SZ | F_SETPIPE_SZ => match &file.borrow().kind {
            Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) => {
                let mut p = p.borrow_mut();
                if cmd == F_SETPIPE_SZ { p.set_size(arg as u32) } else { Ok(p.cap as i64) }
            }
            _ => Err(-EBADF),
        },
        _ => Err(crate::why::inval()),
    }
}

/// 書き込みの寿命の見こみ (F_SET_RW_HINT): (装置, inode の番号) ごと。0 (NOT_SET) のものは置かない
static RW_HINTS: crate::cell::Bkl<alloc::collections::BTreeMap<(u64, u64), u64>> = crate::cell::Bkl::new(alloc::collections::BTreeMap::new());

fn rw_hint(f: &file::OpenFile) -> u64 {
    let st = f.stat();
    RW_HINTS.get().get(&(st.dev, st.ino)).copied().unwrap_or(0)
}

/// 作ったファイルの見こみを消す (同じ番号の前のファイルのものが残らないように)
fn rw_hint_forget(f: &file::OpenFile) {
    let hints = RW_HINTS.get();
    if !hints.is_empty() {
        let st = f.stat();
        hints.remove(&(st.dev, st.ino));
    }
}

/// pipe2 のフラグは O_CLOEXEC、O_NONBLOCK、O_DIRECT (小包モード: 書く口だけにつく) で、ほかは EINVAL (Linux の
/// __do_pipe_flags)。O_NOTIFICATION_PIPE (O_EXCL) は、watch_queue がないので ENOPKG
pub fn pipe2(fds: usize, flags: u64) -> R {
    use crate::arch::abi::O_DIRECT;
    const ENOPKG: i64 = 65;
    let flags = flags as u32 as u64;
    if flags & !(O_CLOEXEC | (O_NONBLOCK | O_DIRECT) as u64 | O_EXCL) != 0 {
        return Err(crate::why::inval());
    }
    if flags & O_EXCL != 0 {
        return Err(-ENOPKG);
    }
    let (r, w) = Pipe::new()?;
    let cloexec = flags & O_CLOEXEC != 0;
    let nb = flags as u32 & O_NONBLOCK;
    let direct = flags as u32 & O_DIRECT;
    if direct != 0
        && let Kind::PipeWrite(p) = &w
    {
        p.borrow_mut().packets = true;
    }
    let p = proc::current().files();
    let rfd = p.add(file::new(r, file::O_RDONLY | nb), cloexec, 0)?;
    let wfd = p.add(file::new(w, file::O_WRONLY | nb | direct), cloexec, 0).inspect_err(|_| drop(p.set(rfd, None)))?;
    let mut b = [0u8; 8];
    b[..4].copy_from_slice(&(rfd as i32).to_le_bytes());
    b[4..].copy_from_slice(&(wfd as i32).to_le_bytes());
    if let Err(e) = out(fds, &b) {
        p.set(rfd, None);
        p.set(wfd, None);
        return Err(e);
    }
    Ok(0)
}

// ---- chattr の印 (Linux の fs/file_attr.c) ----

/// 印 (FS_*_FL) と xflags (FS_XFLAG_*) の、どちらにもあるもの: SYNC、IMMUTABLE、APPEND、NODUMP、NOATIME、DAX、PROJINHERIT、
/// VERITY、CASEFOLD
const FL_XFLAGS: [(u32, u32); 9] = [(0x8, 0x20), (0x10, 0x8), (0x20, 0x10), (0x40, 0x80), (0x80, 0x40), (0x200_0000, 0x8000), (0x2000_0000, 0x200), (0x10_0000, 0x2_0000), (0x4000_0000, 0x4_0000)];
/// FS_COMMON_FL と FS_XFLAG_COMMON (CASEFOLD のほか)
const FS_COMMON_FL: u32 = 0x2210_00f8;
const XFLAG_COMMON: u32 = 0x2_82f8;
/// 読むだけの xflags (PREALLOC、HASATTR、VERITY、CASEFOLD、CASENONPRESERVING) と、知っている xflags みな (FS_XFLAGS_MASK)
const XFLAG_RDONLY: u32 = 0x800e_0002;
const XFLAGS_MASK: u32 = 0x800f_fffb;
const XFLAG_EXTSIZE: u32 = 0x800;
const XFLAG_EXTSZINHERIT: u32 = 0x1000;
const XFLAG_COWEXTSIZE: u32 = 0x1_0000;
const XFLAG_DAX: u32 = 0x8000;
const XFLAG_VERITY: u32 = 0x2_0000;
const XFLAG_PROJINHERIT: u32 = 0x200;

fn flags_to_xflags(flags: u32) -> u32 {
    FL_XFLAGS.iter().filter(|(f, _)| flags & f != 0).fold(0, |a, (_, x)| a | x)
}

fn xflags_to_flags(x: u32) -> u32 {
    FL_XFLAGS.iter().filter(|(_, xf)| x & xf != 0).fold(0, |a, (f, _)| a | f)
}

/// 変える印 (Linux の struct file_kattr): 印から (SETFLAGS) か、xflags と extsize、projid、cowextsize から (FSSETXATTR と
/// file_setattr)
struct FileAttr {
    flags: Option<u32>,
    xflags: u32,
    extsize: u32,
    projid: u32,
    cowextsize: u32,
}

impl FileAttr {
    fn flags(f: u32) -> FileAttr {
        FileAttr { flags: Some(f), xflags: 0, extsize: 0, projid: 0, cowextsize: 0 }
    }
    /// 読むだけの xflags は落とす (Linux の fileattr_fill_xflags の前)
    fn xflags(x: u32, extsize: u32, projid: u32, cowextsize: u32) -> FileAttr {
        FileAttr { flags: None, xflags: x & !XFLAG_RDONLY, extsize, projid, cowextsize }
    }
}

/// 印を変える (Linux の vfs_fileattr_set): 持たないものは ENOTTY、持ち主か CAP_FOWNER (でなければ EPERM)、いまの印を
/// 読んで足りないところを埋め、fileattr_set_prepare のたしかめ (IMMUTABLE と APPEND を変えるのは CAP_LINUX_IMMUTABLE、
/// ユーザーの namespace の中で projid と PROJINHERIT を変えるのは EINVAL、extsize の印の種類、DAX)、それからファイル
/// システム。読むだけのマウント (EROFS) は呼ぶ側で
fn fileattr_set(ino: &InodeRef, mut fa: FileAttr) -> Result<(), i64> {
    let old = ino.fs_flags()?;
    let c = cred::current();
    let m = ino.meta();
    if c.fsuid != m.uid && !c.capable(cred::CAP_FOWNER) {
        return Err(-vfs::EPERM);
    }
    // いまのもの (aios の ext4 と efivarfs は、印で表せない xflags と extsize を持たない: みな 0)
    let old_x = flags_to_xflags(old);
    let old_proj = ino.projid();
    if fa.flags.is_some() {
        fa.projid = old_proj;
    }
    let flags = match fa.flags {
        Some(f) => {
            fa.xflags = flags_to_xflags(f);
            f
        }
        None => xflags_to_flags(fa.xflags) | (old & !FS_COMMON_FL),
    };
    if (flags ^ old) & 0x30 != 0 && !c.capable(cred::CAP_LINUX_IMMUTABLE) {
        return Err(-vfs::EPERM);
    }
    if c.ns.user.is_some() {
        if fa.projid != old_proj || (old_x ^ fa.xflags) & XFLAG_PROJINHERIT != 0 {
            return Err(crate::why::inval());
        }
    } else if fa.projid == u32::MAX {
        return Err(crate::why::inval());
    }
    let (reg, dir) = (m.mode & S_IFMT == vfs::S_IFREG, m.is_dir());
    if (fa.xflags & XFLAG_EXTSIZE != 0 && !reg) || (fa.xflags & XFLAG_EXTSZINHERIT != 0 && !dir) || (fa.xflags & XFLAG_COWEXTSIZE != 0 && !reg && !dir) {
        return Err(crate::why::inval());
    }
    if fa.xflags & XFLAG_DAX != 0 && ((!reg && !dir) || old_x & XFLAG_VERITY != 0) {
        return Err(crate::why::inval());
    }
    if fa.extsize == 0 {
        fa.xflags &= !(XFLAG_EXTSIZE | XFLAG_EXTSZINHERIT);
    }
    if fa.cowextsize == 0 {
        fa.xflags &= !XFLAG_COWEXTSIZE;
    }
    // 印で表せないもの (Linux の fileattr_has_fsx。projid を 0 にもどすのも)
    let fsx = fa.flags.is_none() && (fa.xflags & !XFLAG_COMMON != 0 || fa.extsize != 0 || fa.projid != old_proj || fa.cowextsize != 0);
    ino.set_fs_flags(flags, fsx.then_some(fa.projid))?;
    inotify::self_event(ino, inotify::IN_ATTRIB);
    Ok(())
}

/// file_getattr / file_setattr (Linux 6.17) の、ファイル: フラグ (AT_SYMLINK_NOFOLLOW と AT_EMPTY_PATH のほかは EINVAL) と
/// 大きさ (4096 より大きければ E2BIG、24 より小さければ EINVAL) を見たあとで。空のパスで AT_EMPTY_PATH なら dfd そのもの
/// (O_PATH の口は EBADF: Linux の fdget)、ほかはたどる。None はパイプやソケット (inode に印がない)
fn file_attr_target(dfd: i64, pathp: usize, at_flags: u64) -> Result<Option<(Spot, InodeRef)>, i64> {
    let path = if pathp == 0 && at_flags & AT_EMPTY_PATH != 0 { String::new() } else { user_str(pathp)? };
    if path.is_empty() && at_flags & AT_EMPTY_PATH != 0 && dfd >= 0 {
        let f = file_of(dfd as u64)?;
        let f = f.borrow();
        if f.flags & file::O_PATH != 0 {
            return Err(-EBADF);
        }
        return Ok(match &f.kind {
            Kind::Inode(i, p) => Some((p.clone(), i.clone())),
            _ => None,
        });
    }
    if path.is_empty() {
        return Err(-ENOENT);
    }
    target(dfd, &path, at_flags & AT_SYMLINK_NOFOLLOW).map(Some)
}

fn file_attr_checks(usize_: usize, at_flags: u64) -> Result<(), i64> {
    if at_flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(crate::why::inval());
    }
    if usize_ > 4096 {
        return Err(-E2BIG);
    }
    if usize_ < 24 {
        return Err(crate::why::inval());
    }
    Ok(())
}

/// file_getattr(dfd, path, ufattr, usize, at_flags): 印を struct file_attr (xflags、extsize、nextents、projid、
/// cowextsize。24 バイト。大きい入れものの残りは 0) に。印を持たないものは EOPNOTSUPP
pub fn file_getattr(dfd: i64, pathp: usize, ufattr: usize, usize_: usize, at_flags: u64) -> R {
    file_attr_checks(usize_, at_flags)?;
    let (flags, projid) = match file_attr_target(dfd, pathp, at_flags)?.map(|(_, i)| {
        i.ready(vfs::Soon::Xattr(false));
        i.fs_flags().map(|f| (f, i.projid()))
    }) {
        Some(Ok(f)) => f,
        Some(Err(e)) if e != -ENOTTY => return Err(e),
        _ => return Err(-vfs::EOPNOTSUPP),
    };
    let mut b = vec![0u8; usize_];
    b[..8].copy_from_slice(&((flags_to_xflags(flags) & XFLAGS_MASK) as u64).to_le_bytes());
    b[16..20].copy_from_slice(&projid.to_le_bytes());
    out(ufattr, &b)?;
    Ok(0)
}

/// file_setattr(dfd, path, ufattr, usize, at_flags): struct file_attr を読み (大きい入れものの残りが 0 でなければ E2BIG:
/// copy_struct_from_user)、知らない xflags は EINVAL、たどって、読むだけのマウントなら EROFS、それから fileattr_set
/// (印を持たないものは EOPNOTSUPP)
pub fn file_setattr(dfd: i64, pathp: usize, ufattr: usize, usize_: usize, at_flags: u64) -> R {
    file_attr_checks(usize_, at_flags)?;
    let mut b = vec![0u8; usize_];
    proc::current().pt().copy_in(&mut b, ufattr).ok_or(-EFAULT)?;
    if b[24..].iter().any(|&x| x != 0) {
        return Err(-E2BIG);
    }
    let x = u64::from_le_bytes(b[..8].try_into().unwrap());
    let w = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    if x & !(XFLAGS_MASK as u64) != 0 {
        return Err(crate::why::inval());
    }
    let fa = FileAttr::xflags(x as u32, w(8), w(16), w(20));
    let (at, ino) = file_attr_target(dfd, pathp, at_flags)?.ok_or(-vfs::EOPNOTSUPP)?;
    ino.ready(vfs::Soon::Attr);
    vfs::check_writable(&at.here())?;
    match fileattr_set(&ino, fa) {
        Err(e) if e == -ENOTTY => Err(-vfs::EOPNOTSUPP),
        r => r.map(|_| 0),
    }
}

/// どのファイルにもある ioctl のうち、ファイルシステムのもの (Linux の do_vfs_ioctl。f_op の ioctl より先)。ほかは None
fn vfs_ioctl(f: &FileRef, req: u64, arg: usize) -> Option<R> {
    const FIGETBSZ: u64 = 2;
    const FIOQSIZE: u64 = 0x5460;
    const FICLONE: u64 = 0x4004_9409;
    const FICLONERANGE: u64 = 0x4020_940d;
    const FS_IOC_FIEMAP: u64 = 0xc020_660b;
    Some(match req {
        FS_IOC_FIEMAP => {
            let ino = f.borrow().node().map(|(i, _)| i.clone());
            fiemap(ino, arg)
        }
        FIGETBSZ => {
            let size = f.borrow().stat().blksize as i32;
            out(arg, &size.to_le_bytes()).map(|_| 0)
        }
        // ディスクの上でとっている大きさ (Linux の inode_get_bytes)
        FIOQSIZE => {
            let ino = f.borrow().node().map(|(i, _)| i.meta());
            match ino {
                Some(m) if matches!(m.mode & S_IFMT, vfs::S_IFREG | vfs::S_IFDIR) => out(arg, &(m.blocks * 512).to_le_bytes()).map(|_| 0),
                _ => Err(-ENOTTY),
            }
        }
        // 中身を分けあう写し (reflink): できるファイルシステムはない。答えは Linux の vfs_clone_file_range の順
        FICLONE | FICLONERANGE => (|| {
            let src = if req == FICLONE {
                arg as u32 as u64
            } else {
                let mut b = [0u8; 32];
                proc::current().pt().copy_in(&mut b, arg).ok_or(-EFAULT)?;
                u64::from_le_bytes(b[..8].try_into().unwrap()) as u32 as u64
            };
            let src = file_of(src)?;
            let (a, b) = (src.borrow(), f.borrow());
            let fs = |f: &file::OpenFile| f.node().map(|(i, _)| i.id().0);
            if fs(&a) != fs(&b) {
                return Err(-vfs::EXDEV);
            }
            let (am, bm) = (a.stat().mode & S_IFMT, b.stat().mode & S_IFMT);
            if am == vfs::S_IFDIR || bm == vfs::S_IFDIR {
                return Err(-EISDIR);
            }
            if am != vfs::S_IFREG || bm != vfs::S_IFREG {
                return Err(crate::why::inval());
            }
            let acc = |f: &file::OpenFile| f.flags & 3;
            if acc(&a) == file::O_WRONLY || acc(&b) == file::O_RDONLY || b.flags & file::O_APPEND != 0 {
                return Err(-EBADF);
            }
            Err(-vfs::EOPNOTSUPP)
        })(),
        _ => return None,
    })
}

/// FIEMAP (Linux の ioctl_fiemap と fiemap_prep、iomap_fiemap): ファイルのブロックが、ディスクのどこにあるか。頭 (struct fiemap の 32
/// バイト) を読み、並びを 1 つずつ書き、頭を書きもどす (しくじっても)。並びの数が 0 なら、数えるだけ。いちばんあとの並びには LAST。
/// 印は SYNC (先に書き出す) と XATTR と CACHE で、ほかは EBADR (いけなかった印を書きもどす)
fn fiemap(ino: Option<InodeRef>, arg: usize) -> R {
    const SYNC: u32 = 1;
    const XATTR: u32 = 2;
    const CACHE: u32 = 4;
    const LAST: u32 = 1;
    const NOT_ALIGNED: u32 = 0x100;
    const INLINE: u32 = 0x200;
    const EINTR: i64 = 4;
    const EFBIG: i64 = 27;
    const EBADR: i64 = 53;
    let ino = ino.filter(|i| i.fiemap(false, 0, 0).is_some()).ok_or(-vfs::EOPNOTSUPP)?;
    let mut h = [0u8; 32];
    proc::current().pt().copy_in(&mut h, arg).ok_or(-EFAULT)?;
    let (start, len) = (u64::from_le_bytes(h[..8].try_into().unwrap()), u64::from_le_bytes(h[8..16].try_into().unwrap()));
    let word = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
    let (mut flags, room) = (word(16) & !CACHE, word(24));
    if room > u32::MAX / 56 {
        return Err(crate::why::inval());
    }
    let mut mapped = 0u32;
    // 並び 1 つを書く。もう書けなければ false
    let mut put = |p: &vfs::Piece, more: u32| -> Result<bool, i64> {
        if room == 0 {
            mapped += 1;
            return Ok(true);
        }
        if mapped >= room {
            return Ok(false);
        }
        let mut b = [0u8; 56];
        b[..8].copy_from_slice(&p.logical.to_le_bytes());
        b[8..16].copy_from_slice(&p.physical.to_le_bytes());
        b[16..24].copy_from_slice(&p.len.to_le_bytes());
        b[40..44].copy_from_slice(&(p.flags | more | if p.flags & INLINE != 0 { NOT_ALIGNED } else { 0 }).to_le_bytes());
        out(arg + 32 + mapped as usize * 56, &b)?;
        mapped += 1;
        Ok(mapped < room)
    };
    let mut run = || -> Result<(), i64> {
        let max = ino.max_bytes();
        if len == 0 {
            return Err(crate::why::inval());
        }
        if start >= max {
            return Err(-EFBIG);
        }
        let end = start + len.min(max - start);
        let xattr = flags & XATTR != 0;
        flags &= !XATTR;
        if flags & !SYNC != 0 {
            flags &= !SYNC;
            return Err(-EBADR);
        }
        if flags & SYNC != 0 {
            vfs::sync_one_wait(&ino, Some(true))?;
        }
        // 次があるかがわかるまで、1 つ持っておく (いちばんあとのものに LAST をつける)
        let (mut at, mut held) = (start, None);
        while at < end {
            let (list, next) = ino.fiemap(xattr, at, end).ok_or(-vfs::EOPNOTSUPP)??;
            for p in list {
                if let Some(h) = held.replace(p)
                    && !put(&h, 0)?
                {
                    return Ok(());
                }
            }
            at = next.max(at + 1);
            proc::give_way();
            if crate::signal::fatal_pending(proc::current()) {
                return Err(-EINTR);
            }
        }
        held.map_or(Ok(()), |h| put(&h, LAST).map(|_| ()))
    };
    let r = run();
    h[16..20].copy_from_slice(&flags.to_le_bytes());
    h[20..24].copy_from_slice(&mapped.to_le_bytes());
    out(arg, &h)?;
    r.map(|_| 0)
}

pub fn ioctl(fd: u64, req: u64, arg: usize) -> R {
    let f = file_of(fd)?;
    // O_PATH の fd は ioctl に使えない (Linux の fdget)
    if f.borrow().flags & file::O_PATH != 0 {
        return Err(-EBADF);
    }
    // LSM (security_file_ioctl): landlock は、デバイスの ioctl を開いたときの IOCTL_DEV の許しで (fd の印などはいつもよい)
    crate::security::file_ioctl(&f, req)?;
    // FIOCLEX / FIONCLEX: どの fd でも close-on-exec を立てる / 外す (Linux の do_vfs_ioctl。fcntl の F_SETFD と同じ。
    // 前はデバイスやソケットで ENOTTY: CPython の os.set_inheritable は fcntl にまわっていた)
    const FIOCLEX: u64 = 0x5451;
    const FIONCLEX: u64 = 0x5450;
    if req == FIOCLEX || req == FIONCLEX {
        if let Some(e) = proc::current().files().fds.get_mut(fd as usize).and_then(|f| f.as_mut()) {
            e.cloexec = req == FIOCLEX;
        }
        return Ok(0);
    }
    if let Some(r) = vfs_ioctl(&f, req, arg) {
        return r;
    }
    // ソケットの持ち主 (Linux の sock_ioctl): FIOSETOWN と SIOCSPGRP は F_SETOWN、FIOGETOWN と SIOCGPGRP は F_GETOWN
    if (0x8901..=0x8904).contains(&req) && f.borrow().stat().mode & S_IFMT == vfs::S_IFSOCK {
        if req == 0x8901 || req == 0x8902 {
            let mut v = [0u8; 4];
            proc::current().pt().copy_in(&mut v, arg).ok_or(-EFAULT)?;
            return crate::fasync::setown(&f, i32::from_le_bytes(v));
        }
        out(arg, &(crate::fasync::getown(&f) as i32).to_le_bytes())?;
        return Ok(0);
    }
    // FIOASYNC: O_ASYNC (fasync.rs)。fasync のないものは ENOTTY (Linux の ioctl_fioasync)
    const FIOASYNC: u64 = 0x5452;
    if req == FIOASYNC {
        let mut v = [0u8; 4];
        proc::current().pt().copy_in(&mut v, arg).ok_or(-EFAULT)?;
        let on = u32::from_le_bytes(v) != 0;
        if on != (f.borrow().flags & crate::fasync::FASYNC != 0) && crate::fasync::toggle(fd as i32, &f, on).is_none() {
            return Err(-25);
        }
        return Ok(0);
    }
    if req == FIONBIO {
        let mut v = [0u8; 4];
        proc::current().pt().copy_in(&mut v, arg).ok_or(-EFAULT)?;
        let on = u32::from_le_bytes(v) != 0;
        let mut f = f.borrow_mut();
        f.flags = if on { f.flags | O_NONBLOCK } else { f.flags & !O_NONBLOCK };
        if let Kind::Ops(o) = &f.kind {
            o.set_nonblock(on);
        }
        return Ok(0);
    }
    // 装置とソケット (ディスク、画面、キーボードやマウス、音、ソケットのネットワークのインターフェース (ip、networkd) と
    // SIOCOUTQ・SIOCATMARK ...: FileOps の ioctl。Linux の f_op->unlocked_ioctl)。音の DRAIN と WRITEI は待つことがあるので、
    // OpenFile を借りたままにしない
    let ops = match &f.borrow().kind {
        Kind::Ops(o) => Some((o.clone(), f.borrow().flags & crate::file::O_NONBLOCK != 0)),
        _ => None,
    };
    if let Some((o, nonblock)) = ops
        && let Some(r) = o.ioctl(req, arg, nonblock)
    {
        return r;
    }
    // FIBMAP (Linux の file_ioctl の ioctl_fibmap: ふつうのファイルだけ。ほかは f_op の ioctl へ: FUSE のディレクトリは IOCTL)。
    // CAP_SYS_RAWIO がなければ EPERM、負は EINVAL。ファイルシステムが bmap を持たなければ (tmpfs、proc ...) EINVAL で、
    // しくじったら 0 を書く
    const FIBMAP: u64 = 1;
    if req == FIBMAP {
        let ino = match &f.borrow().kind {
            Kind::Inode(i, _) if i.meta().mode & S_IFMT == vfs::S_IFREG => Some(i.clone()),
            _ => None,
        };
        if let Some(ino) = ino {
            const ERANGE: i64 = 34;
            if !crate::cred::current().capable(crate::cred::CAP_SYS_RAWIO) {
                return Err(-vfs::EPERM);
            }
            let mut v = [0u8; 4];
            proc::current().pt().copy_in(&mut v, arg).ok_or(-EFAULT)?;
            let b = i32::from_le_bytes(v);
            if b < 0 {
                return Err(crate::why::inval());
            }
            let (blk, r) = match ino.bmap(b as u64) {
                None => (0, Err(crate::why::inval())),
                Some(Ok(x)) if x > i32::MAX as u64 => (0, Err(-ERANGE)),
                Some(Ok(x)) => (x as i32, Ok(0)),
                Some(Err(e)) => (0, Err(e)),
            };
            out(arg, &blk.to_le_bytes())?;
            return r;
        }
    }
    // pidfd (PIDFD_GET_INFO: pidfd.rs)
    let pidfd = match &f.borrow().kind {
        Kind::PidFd(pid) => Some((*pid, f.borrow().flags & file::PIDFD_THREAD != 0)),
        _ => None,
    };
    if let Some((pid, thread)) = pidfd {
        return crate::pidfd::ioctl(pid, thread, req, arg);
    }
    // seccomp の listener (NOTIF_RECV は眠るので、OpenFile を借りたままにしない)
    let listener = match &f.borrow().kind {
        Kind::SeccompNotify(l) => Some(l.clone()),
        _ => None,
    };
    if let Some(l) = listener {
        return l.ioctl(req, arg);
    }
    // nsfs の口 (/proc/PID/ns/X: NS_GET_NSTYPE、NS_GET_ID ...。ns.rs)
    let ns_ino = match &f.borrow().kind {
        Kind::Inode(i, _) => Some(i.clone()),
        _ => None,
    };
    if let Some(i) = ns_ino
        && let Some(r) = crate::ns::nsfs_ioctl(&i, req, arg)
    {
        return r;
    }
    // FS_IOC_GETFLAGS / SETFLAGS (lsattr / chattr) と FS_IOC_FSGETXATTR / FSSETXATTR (xfs_io)。Linux の ioctl_getflags ほか:
    // 持つのは ext4 と efivarfs (ほかは ENOTTY)
    const FS_IOC_GETFLAGS: u64 = 0x8008_6601;
    const FS_IOC_SETFLAGS: u64 = 0x4008_6602;
    const FS_IOC_FSGETXATTR: u64 = 0x801c_581f;
    const FS_IOC_FSSETXATTR: u64 = 0x401c_5820;
    if matches!(req, FS_IOC_GETFLAGS | FS_IOC_SETFLAGS | FS_IOC_FSGETXATTR | FS_IOC_FSSETXATTR) {
        let ino = match &f.borrow().kind {
            Kind::Inode(i, _) => i.clone(),
            _ => return Err(-ENOTTY),
        };
        ino.ready(if matches!(req, FS_IOC_GETFLAGS | FS_IOC_FSGETXATTR) { vfs::Soon::Xattr(false) } else { vfs::Soon::Attr });
        match req {
            FS_IOC_GETFLAGS => return out(arg, &ino.fs_flags()?.to_le_bytes()).map(|_| 0),
            FS_IOC_FSGETXATTR => {
                let x = flags_to_xflags(ino.fs_flags()?) & XFLAGS_MASK;
                let mut b = [0u8; 28];
                b[..4].copy_from_slice(&x.to_le_bytes());
                b[12..16].copy_from_slice(&ino.projid().to_le_bytes());
                return out(arg, &b).map(|_| 0);
            }
            FS_IOC_SETFLAGS => {
                let mut v = [0u8; 4];
                proc::current().pt().copy_in(&mut v, arg).ok_or(-EFAULT)?;
                writable_file(&f)?;
                return fileattr_set(&ino, FileAttr::flags(u32::from_le_bytes(v))).map(|_| 0);
            }
            _ => {
                let mut b = [0u8; 28];
                proc::current().pt().copy_in(&mut b, arg).ok_or(-EFAULT)?;
                let w = |i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
                if w(0) & !XFLAGS_MASK != 0 {
                    return Err(-vfs::EOPNOTSUPP);
                }
                writable_file(&f)?;
                return fileattr_set(&ino, FileAttr::xflags(w(0), w(1), w(3), w(4))).map(|_| 0);
            }
        }
    }
    // FIONREAD: いま読めるバイト数 (パイプ、AF_UNIX のソケット (listen しているものは EINVAL)、TCP / UDP のソケット、
    // ふつうのファイル)。端末のものは tty の ioctl で
    const FIONREAD: u64 = 0x541b;
    if req == FIONREAD {
        // 写すあいだは借りない (フォルトで眠ることがある)
        let n = {
            let f = f.borrow();
            match &f.kind {
                Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) => Some(p.borrow().len() as i64),
                Kind::Ops(o) => o.fionread().transpose()?.map(|n| n as i64),
                // ふつうのファイルは大きさ - 位置 (終わりより先なら負。int に入らなければ INT_MIN か INT_MAX: Linux の
                // do_vfs_ioctl の clamp_t)
                Kind::Inode(ino, _) if ino.meta().mode & S_IFMT == vfs::S_IFREG => Some(ino.meta().size as i64 - f.offset as i64),
                _ => None,
            }
        };
        if let Some(n) = n {
            return out(arg, &(n.clamp(i32::MIN as i64, i32::MAX as i64) as i32).to_le_bytes()).map(|_| 0);
        }
    }
    // ファイルシステムが自分で (Linux の f_op->unlocked_ioctl: FUSE の IOCTL)
    let ino = match &f.borrow().kind {
        Kind::Inode(i, _) => Some(i.clone()),
        _ => None,
    };
    if let Some(i) = ino
        && let Some(r) = i.ioctl(req, arg)
    {
        return r;
    }
    let (tty, master) = match &f.borrow().kind {
        Kind::Tty(t) => (t.clone(), false),
        Kind::PtyMaster(t) => (t.clone(), true),
        _ => return Err(-ENOTTY),
    };
    crate::tty::ioctl(&tty, master, req, arg)
}

pub fn getcwd(buf: usize, len: usize) -> R {
    let files = proc::current().files();
    // 消されたディレクトリにいれば ENOENT (Linux の d_unlinked。fchdir で入ったものも、同じ名前で作りなおされていても)。
    // そのあとディレクトリが消えていなければ、もう見ない (大きなロックなしの file::fast_getcwd も)
    let gone = vfs::dirs_gone();
    if files.cwd_seen.get() != gone {
        if files.cwd_ino.is_none() {
            files.cwd_ino = vfs::cwd_inode(&files.cwd()).ok().filter(|i| i.meta().is_dir());
        }
        if !files.cwd_ino.as_ref().is_some_and(|i| i.meta().nlink != 0) {
            return Err(-ENOENT);
        }
        files.cwd_seen.set(gone);
    }
    // chroot の中ではルートからのパス。根の外 (chroot の前の cwd、failfs の根) は ENOENT。
    // aios がえらんだちがい (getcwd-unreachable): Linux は本当のルートからのパスの前に "(unreachable)" をつけて返す (/ では
    // じまらない)。glibc と musl はそれを ENOENT にするが、システムコールをじかに呼ぶものはパスと思って使ってしまう
    // (CVE-2018-1000001)。ほかのマウントの namespace と、はなれたマウント (印つき: home.rs) も、根の外
    let cwd = vfs::seen_under(&files.cwd(), &files.root_spot()).ok_or(-ENOENT)?;
    let mut s = Vec::with_capacity(cwd.len() + 2);
    s.push(b'/');
    s.extend_from_slice(cwd.as_bytes());
    s.push(0);
    if s.len() > len {
        return Err(-ERANGE);
    }
    out(buf, &s)?;
    Ok(s.len() as i64)
}

pub fn chdir(pathp: usize) -> R {
    let path = user_str(pathp)?;
    let files = proc::current().files();
    // 引くあいだに眠ると、ほかのスレッドの chdir や、ほかの人の rename (vfs::renamed) が cwd の文字を入れかえる
    let (full, ino) = vfs::lookup(&files.cwd(), &path, true)?;
    if !ino.meta().is_dir() {
        return Err(-ENOTDIR);
    }
    // サーバーが決めるもの (Linux の MAY_CHDIR: FUSE の ACCESS)
    match ino.access(PX) {
        Some(r) => r?,
        None => cred::current().check(&ino.meta(), PX)?,
    }
    crate::home::may_hold(&full, 1)?;
    files.set_cwd_at(full, Some(ino));
    Ok(0)
}

/// chroot(path): このプロセス (と子) の / を path にする。root か、ユーザーの namespace の中 (Linux の
/// ns_capable(current_user_ns(), CAP_SYS_CHROOT): unshare -r chroot DIR。中の setuid は効かず、外の自分のファイルの
/// 見えかたが変わるだけ。LSM は聞く)
pub fn chroot(pathp: usize) -> R {
    let path = user_str(pathp)?;
    let files = proc::current().files();
    // Linux と同じ順: 引く、ディレクトリか、通れるか (MAY_EXEC)、CAP_SYS_CHROOT
    let (full, ino) = vfs::lookup(&files.cwd(), &path, true)?;
    if !ino.meta().is_dir() {
        return Err(-ENOTDIR);
    }
    cred::current().check(&ino.meta(), PX)?;
    // 砂場 (landlock) の中でもできる (Linux の landlock は chroot を見ない: 書けるところは inode で決まるので変わらない)。
    // aibox --image は seccomp で止める (chroot だけの container の外へ出られないように)
    if !may_chroot(cred::current()) {
        return Err(-cred::EPERM);
    }
    crate::home::may_hold(&full, 1)?;
    files.set_root(full, Some(ino));
    Ok(0)
}

/// CAP_SYS_CHROOT があるか (いまのユーザーの namespace の中で: Linux の ns_capable(current_user_ns(), ...))
fn may_chroot(c: &Cred) -> bool {
    c.ns_cap(cred::CAP_SYS_CHROOT)
}

/// fchroot(fd, flags) (Linux 7.4): 開いているディレクトリ (O_PATH でもよい) を根に。fd が FD_FAILFS_ROOT なら、なにも
/// 見えない根 (vfs::FAILFS: 絶対パスはみな EOPNOTSUPP)。こちらは CAP_SYS_CHROOT がなくても、no_new_privs で (でなければ
/// EPERM)、表をほかのスレッドと分けておらず (EINVAL: 分けた人が setuid のプログラムを動かせる)、chroot の中でなければ
/// (EPERM: 前の根の .. の止めがなくなる) できる
pub fn fchroot(fd: i64, flags: u64) -> R {
    const FD_FAILFS_ROOT: i64 = -10004;
    if flags != 0 {
        return Err(crate::why::inval());
    }
    let p = proc::current();
    let root = if fd == FD_FAILFS_ROOT {
        let c = cred::current();
        if !may_chroot(c) {
            if !c.no_new_privs {
                return Err(-cred::EPERM);
            }
            if !p.files.as_ref().is_some_and(|f| f.private()) {
                return Err(crate::why::inval());
            }
            if proc::chrooted() {
                return Err(-cred::EPERM);
            }
        }
        (String::from(vfs::FAILFS), None)
    } else {
        let f = file_of(fd as u64)?;
        let (ino, path) = match &f.borrow().kind {
            Kind::Inode(i, p) if i.meta().is_dir() => (i.clone(), String::from(p.here().trim_matches('/'))),
            _ => return Err(-ENOTDIR),
        };
        cred::current().check(&ino.meta(), PX)?;
        if !may_chroot(cred::current()) {
            return Err(-cred::EPERM);
        }
        (path, Some(ino))
    };
    p.files().set_root(root.0, root.1);
    Ok(0)
}

/// マウントしてよいか (Linux の may_mount: いるマウントの namespace の持ち主のユーザーの namespace に CAP_SYS_ADMIN。Own::may)。
/// 砂場 (landlock) の中からはだめ (Linux と同じ)
pub fn may_mount() -> Result<(), i64> {
    let c = cred::current();
    if c.sandbox.is_some() || !c.ns.mnt.as_ref().map_or_else(|| c.capable(cred::CAP_SYS_ADMIN), |m| m.own.may(c, cred::CAP_SYS_ADMIN)) {
        return Err(-cred::EPERM);
    }
    Ok(())
}

/// path と inode の O_PATH の口 (open_tree、fsmount: Linux の dentry_open(path, O_PATH))
pub fn path_fd(ino: InodeRef, at: Spot, cloexec: bool) -> Result<(i64, FileRef), i64> {
    let f = file::new(Kind::Inode(ino, at), file_flags(O_PATH));
    let fd = proc::current().files().add(f.clone(), cloexec, 0)?;
    Ok((fd as i64, f))
}

const MS_RDONLY: u64 = 1;
const MS_REMOUNT: u64 = 32;
const MS_BIND: u64 = 1 << 12;
const MS_MOVE: u64 = 1 << 13;
const MS_REC: u64 = 1 << 14;
const MS_SILENT: u64 = 1 << 15;
const MS_PROPAGATION: u64 = (1 << 17) | (1 << 18) | (1 << 19) | (1 << 20);
const MS_NOUSER: u64 = 1 << 31;
const MS_NOATIME: u64 = 1024;
const MS_NODIRATIME: u64 = 2048;
const MS_RELATIME: u64 = 1 << 21;
const MS_STRICTATIME: u64 = 1 << 24;

/// mount(2) の MS_* からマウントの印 (vfs::ATTR_*: Linux の path_mount の mnt_flags)
fn ms_attrs(flags: u64) -> u32 {
    const MS_NOSUID: u64 = 2;
    const MS_NODEV: u64 = 4;
    const MS_NOEXEC: u64 = 8;
    const MS_NOSYMFOLLOW: u64 = 256;
    let mut a = 0;
    for (ms, at) in [(MS_NOSUID, vfs::ATTR_NOSUID), (MS_NODEV, vfs::ATTR_NODEV), (MS_NOEXEC, vfs::ATTR_NOEXEC), (MS_NODIRATIME, vfs::ATTR_NODIRATIME), (MS_NOSYMFOLLOW, vfs::ATTR_NOSYMFOLLOW)] {
        if flags & ms != 0 {
            a |= at;
        }
    }
    if flags & MS_NOATIME != 0 {
        a |= vfs::ATTR_NOATIME;
    } else if flags & MS_STRICTATIME != 0 {
        a |= vfs::ATTR_STRICTATIME;
    }
    a
}

/// mount(source, target, fstype, flags, data): tmpfs、proc、sysfs、bind (MS_BIND、ディレクトリとファイル。MS_REC なら下の
/// マウントも)、移す (MS_MOVE)。伝わり方 (MS_PRIVATE など) は、aios ではいつも private なので何もしない。MS_RDONLY で読むだけ
/// (MS_REMOUNT で付けなおせる)。MS_NOSUID、MS_NODEV、MS_NOEXEC、atime のものはマウントの印に (vfs::ATTR_*)
/// 見るものも使うものも、写したもの、1 度だけたどったもの
pub fn mount(srcp: usize, targetp: usize, typep: usize, flags: u64, datap: usize) -> R {
    // Linux の ksys_mount: 引数をみな写してから (使わないものも。さわれなければ EFAULT)
    let name = |p: usize| if p == 0 { Ok(None) } else { user_str(p).map(Some).map_err(|e| if e == -vfs::ENAMETOOLONG { crate::why::inval() } else { e }) };
    let (fstype, src, data) = (name(typep)?, name(srcp)?, mount_data(datap)?);
    // 古い印 (MS_MGC_VAL) は落とす
    let flags = if flags & 0xffff_0000 == 0xc0ed_0000 { flags & !0xffff_0000 } else { flags };
    let cwd = proc::current().files().cwd();
    // do_mount と path_mount の順: マウント先をたどり (ENOENT)、LSM (security_sb_mount)、それから may_mount (EPERM)
    let (full, dir) = vfs::lookup(&cwd, &user_str(targetp)?, true)?;
    let to = Spot::new(full);
    if flags & MS_NOUSER != 0 {
        return Err(crate::why::inval());
    }
    // bind と、移すもののもと: たどるのは 1 度 (LSM が見たものを使う)。だめなら、そのわけは許しのあとで
    let old = flags & MS_REMOUNT == 0 && (flags & MS_BIND != 0 || flags & (MS_MOVE | MS_PROPAGATION) == MS_MOVE);
    let from = old.then(|| match src.as_deref() {
        None | Some("") => Err(crate::why::inval()),
        Some(s) => vfs::lookup(&cwd, s, true).map(|(p, i)| (Spot::new(p), i)),
    });
    lsm_mount(flags, &to.here(), dir.meta().is_dir(), from.as_ref(), src.as_deref(), fstype.as_deref(), data.as_deref())?;
    may_mount()?;
    let ro = flags & MS_RDONLY != 0;
    // 付けなおし (mount -o remount,ro): いちばん上のマウントを読むだけに / 書けるように。MS_BIND があればマウントだけ
    // (Linux の do_reconfigure_mnt)、なければファイルシステムも (do_remount: SB_RDONLY も)
    if flags & MS_REMOUNT != 0 {
        // atime のしかたを言わなければ、前のまま (Linux の path_mount)
        let keep_atime = flags & (MS_NOATIME | MS_NODIRATIME | MS_RELATIME | MS_STRICTATIME) == 0;
        let (bind, data) = (flags & MS_BIND != 0, data.unwrap_or_default());
        vfs::remount(&to.here(), ms_attrs(flags) | if ro { vfs::ATTR_RDONLY } else { 0 }, keep_atime, !bind, if bind { "" } else { &data })?;
        return Ok(0);
    }
    if flags & MS_BIND == 0 && flags & MS_PROPAGATION != 0 {
        // 伝わり方 (Linux の do_change_type): マウントの根に、1 つだけ
        let kind = flags & !(MS_REC | MS_SILENT);
        return if vfs::mounted(&to.here()) && kind & !MS_PROPAGATION == 0 && kind.is_power_of_two() { Ok(0) } else { Err(crate::why::inval()) };
    }
    if let Some(from) = from {
        let (from, s) = from?;
        if flags & MS_BIND == 0 {
            vfs::move_mount(&from.here(), &to.here())?;
            return Ok(0);
        }
        // ディレクトリにはディレクトリを、ファイル (デバイスなども) にはファイルを (Linux の graft_tree: ちがえば ENOTDIR)。
        // ファイルの bind は、そのファイルの inode にかぶせる (ハードリンクのほかの名前からも同じに見える)
        if s.meta().is_dir() != dir.meta().is_dir() {
            return Err(-ENOTDIR);
        }
        vfs::mount_bind(&to.here(), s, &from.here(), ro, ms_attrs(flags), flags & MS_REC != 0)?;
        return Ok(0);
    }
    let (fstype, data) = (fstype.ok_or_else(crate::why::inval)?, data.unwrap_or_default());
    let root = match fstype.as_str() {
        // data のオプション (mode、uid、gid、size、nr_inodes ...: 知らないものは EINVAL)。わたされなければ /tmp と同じく、
        // だれでも作れて他人のものは消せない (Linux の tmpfs の既定 1777)。持ち主はマウントした人 (Linux の
        // shmem_init_fs_context: current_fsuid / fsgid。ユーザーの namespace の中では中の自分に見える)
        "tmpfs" => crate::tmpfs::parse_data(&data)?.new_root()?,
        // 装置のないもの (proc、sysfs、securityfs、efivarfs、cgroup2: vfs::register_filesystem で置いたもの。知らなければ
        // ENODEV)。data は、見るもの (cgroup2 の nsdelegate) にわたす。ブロック装置の上のもの (fuseblk) には、もとと
        // 読むだけかも
        t => vfs::mount_fs(t, src.as_deref(), &data, ro)?,
    };
    // MS_RDONLY の新しい tmpfs と FUSE は、マウントもファイルシステムも読むだけ (Linux の SB_RDONLY と MNT_READONLY)。
    // proc などの分けあうファイルシステムは、マウントだけ
    if ro && (fstype == "tmpfs" || matches!(fstype.split('.').next(), Some("fuse" | "fuseblk"))) {
        vfs::set_sb_ro(root.id().0, true);
    }
    // (根がファイルのもの (FUSE の rootmode) はファイルに、ディレクトリのものはディレクトリに)
    let r = vfs::mount_ro(&to.here(), root.clone(), src.as_deref().unwrap_or("none"), &fstype, ro, ms_attrs(flags));
    r.inspect_err(|_| vfs::unused(root)).map(|_| 0)
}

/// mount(2) の data (Linux の copy_mount_options): 1 ページまで、さわれるところまで。はじめからさわれなければ EFAULT
fn mount_data(p: usize) -> Result<Option<String>, i64> {
    const PAGE: usize = 4096;
    if p == 0 {
        return Ok(None);
    }
    let pt = proc::current().pt();
    let b = pt.copy_in_str(p, PAGE - 1).or_else(|| {
        let mut c = [0u8];
        pt.copy_in(&mut c, p)?;
        Some((0..PAGE - 1).map_while(|i| pt.copy_in(&mut c, p + i).filter(|_| c[0] != 0).map(|_| c[0])).collect())
    });
    b.map(|b| Some(String::from_utf8_lossy(&b).into_owned())).ok_or(-EFAULT)
}

/// マウントのもとのブロック装置 (Linux の lookup_bdev): 空のパスは EINVAL、たどれなければそのエラー、開けないところ
/// (vfs::may_open_dev) のものは EACCES、ブロック装置でなければ ENOTBLK。(major, minor) を返す
pub fn lookup_bdev(path: &str) -> Result<(u32, u32), i64> {
    const ENOTBLK: i64 = 15;
    if path.is_empty() {
        return Err(crate::why::inval());
    }
    let cwd = proc::current().files().cwd();
    let (full, ino) = vfs::lookup(&cwd, path, true)?;
    if ino.meta().mode & S_IFMT != vfs::S_IFBLK {
        return Err(-ENOTBLK);
    }
    if !vfs::may_open_dev(&full, &ino) {
        return Err(-cred::EACCES);
    }
    fs::dev_of(&ino).ok_or(-ENOTBLK)
}

/// umount2(target, flags): いちばん上にかぶせたものを外す。MNT_DETACH はその下のマウントもいっしょに、UMOUNT_NOFOLLOW は
/// 最後のリンクをたどらない。MNT_FORCE はファイルシステムに先に知らせる (FUSE はつながりを切る)。知らない flags は EINVAL
pub fn umount2(targetp: usize, flags: u64) -> R {
    const MNT_FORCE: u64 = 1;
    const MNT_DETACH: u64 = 2;
    const MNT_EXPIRE: u64 = 4;
    const UMOUNT_NOFOLLOW: u64 = 8;
    if flags & !(MNT_FORCE | MNT_DETACH | MNT_EXPIRE | UMOUNT_NOFOLLOW) != 0 {
        return Err(crate::why::inval());
    }
    may_mount()?;
    let cwd = proc::current().files().cwd();
    let full = vfs::topmost(vfs::lookup(&cwd, &user_str(targetp)?, flags & UMOUNT_NOFOLLOW == 0)?.0);
    // LSM (security_sb_umount。AppArmor): マウントの根でなければ (EINVAL) のあと、外す前に
    if crate::security::path_mediated() {
        if !vfs::mounted(&full) {
            return Err(crate::why::inval());
        }
        crate::security::sb_umount(&crate::security::path_name(&full, true))?;
    }
    vfs::umount(&full, flags & (MNT_FORCE | MNT_DETACH | MNT_EXPIRE))?;
    Ok(0)
}

/// pivot_root(new_root, put_old) (Linux の fs/namespace.c): マウントしてよいか (EPERM)、new_root と put_old をたどる
/// (ディレクトリでなければ ENOTDIR)。あとは vfs::pivot_root
pub fn pivot_root(newp: usize, oldp: usize) -> R {
    may_mount()?;
    let files = proc::current().files();
    let cwd = files.cwd();
    let (new, ni) = vfs::lookup(&cwd, &user_str(newp)?, true)?;
    if !ni.meta().is_dir() {
        return Err(-ENOTDIR);
    }
    let (old, oi) = vfs::lookup(&cwd, &user_str(oldp)?, true)?;
    if !oi.meta().is_dir() {
        return Err(-ENOTDIR);
    }
    let root = files.root();
    vfs::pivot_root(&root, &new, &old, &oi)?;
    Ok(0)
}

const AT_HANDLE_MNT_ID_UNIQUE: u64 = 0x001;
const AT_HANDLE_CONNECTABLE: u64 = 0x002;
const AT_HANDLE_FID: u64 = 0x200;
/// handle_type の上の印 (Linux の FILEID_IS_CONNECTABLE と FILEID_IS_DIR)
const FILEID_IS_CONNECTABLE: i32 = 0x10000;
const FILEID_IS_DIR: i32 = 0x20000;
const MAX_HANDLE_SZ: u32 = 128;
const ESTALE: i64 = 116;

/// name_to_handle_at(dirfd, path, handle, mount_id, flags) (Linux の fs/fhandle.c): flags は AT_SYMLINK_FOLLOW、
/// AT_EMPTY_PATH、AT_HANDLE_FID、AT_HANDLE_MNT_ID_UNIQUE、AT_HANDLE_CONNECTABLE だけ (CONNECTABLE は FID とも
/// EMPTY_PATH ともいっしょにできない: EINVAL)。たどってから、解けるハンドルを作れないファイルシステム (FID なら
/// どれでも) は EOPNOTSUPP、handle を読めなければ EFAULT、handle_bytes が 128 をこえれば EINVAL、入らなければ要る大きさと
/// 種類 255 を書いて EOVERFLOW。mount_id は statx の stx_mnt_id (UNIQUE なら 64 ビットの番号)
pub fn name_to_handle_at(dirfd: i64, pathp: usize, handlep: usize, midp: usize, flags: u64) -> R {
    const EOPNOTSUPP: i64 = 95;
    const AT_SYMLINK_FOLLOW: u64 = 0x400;
    if flags & !(AT_SYMLINK_FOLLOW | AT_EMPTY_PATH | AT_HANDLE_FID | AT_HANDLE_MNT_ID_UNIQUE | AT_HANDLE_CONNECTABLE) != 0 {
        return Err(crate::why::inval());
    }
    let connectable = flags & AT_HANDLE_CONNECTABLE != 0;
    let fid = flags & AT_HANDLE_FID != 0;
    if connectable && flags & (AT_HANDLE_FID | AT_EMPTY_PATH) != 0 {
        return Err(crate::why::inval());
    }
    let path = user_str(pathp)?;
    let nofollow = if flags & AT_SYMLINK_FOLLOW != 0 { 0 } else { AT_SYMLINK_NOFOLLOW };
    let (full, ino) = if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return Err(-ENOENT);
        }
        if dirfd == AT_FDCWD {
            let cwd = proc::current().files().cwd();
            let i = vfs::cwd_inode(&cwd)?;
            (cwd, i)
        } else {
            let f = file_of(dirfd as u64)?;
            // ユーザーのメモリを写すと眠ることがあるので、口は借りたままにしない
            let of = {
                let b = f.borrow();
                match (b.node(), &b.kind) {
                    (Some((i, p)), _) => Ok((p.here().trim_start_matches('/').into(), i.clone())),
                    (None, Kind::PidFd(pid)) => Err(*pid as u64),
                    _ => return Err(-EOPNOTSUPP),
                }
            };
            match of {
                Ok(o) => o,
                // pidfd (pidfs): 使いまわさない番号の 8 バイト
                Err(pid) => {
                    let room = handle_room(handlep)?;
                    return handle_out(handlep, midp, flags, room, vfs::PIDFS_MNT, crate::pidfd::FILEID_KERNFS, &pid.to_le_bytes());
                }
            }
        }
    } else {
        at_full(dirfd, &path, nofollow)?
    };
    let (decode, decode_parent) = ino.can_decode_fh();
    if !fid && (!decode || (connectable && !decode_parent)) {
        return Err(-EOPNOTSUPP);
    }
    let room = handle_room(handlep)?;
    let dir = ino.meta().is_dir();
    let parent = if connectable && !dir { Some(vfs::resolve("", dir_of(&full), true)?) } else { None };
    // ファイルシステムのもの。FID でそれがなければ、番号と generation (0) の 8 バイト (Linux の exportfs_encode_inode_fh)
    let (mut ty, fh) = match ino.encode_fh(parent.as_ref()) {
        Some(h) => h,
        None if fid => (1, [(ino.id().1 as u32).to_le_bytes(), 0u32.to_le_bytes()].concat()),
        None => return Err(-EOPNOTSUPP),
    };
    if connectable {
        ty |= FILEID_IS_CONNECTABLE | if dir { FILEID_IS_DIR } else { 0 };
    }
    handle_out(handlep, midp, flags, room, vfs::mount_of(&full).0, ty, &fh)
}

/// name_to_handle_at の入れ物の大きさ (handle_bytes)
fn handle_room(handlep: usize) -> Result<u32, i64> {
    let mut b = [0u8; 8];
    proc::current().pt().copy_in(&mut b, handlep).ok_or(-EFAULT)?;
    let room = u32::from_le_bytes(b[..4].try_into().unwrap());
    if room > MAX_HANDLE_SZ {
        return Err(crate::why::inval());
    }
    Ok(room)
}

/// name_to_handle_at の答え: マウントの番号と、ハンドル (種類 ty、中身 fh)。入れ物 (room) に入らなければ、要る大きさと
/// EOVERFLOW
fn handle_out(handlep: usize, midp: usize, flags: u64, room: u32, mnt: u64, ty: i32, fh: &[u8]) -> R {
    const EOVERFLOW: i64 = 75;
    let fits = fh.len() as u32 <= room & !3;
    if flags & AT_HANDLE_MNT_ID_UNIQUE != 0 {
        out(midp, &vfs::unique_mnt_id(mnt).to_le_bytes())?;
    } else {
        out(midp, &(mnt as u32).to_le_bytes())?;
    }
    let mut o = Vec::with_capacity(8 + fh.len());
    o.extend_from_slice(&(fh.len() as u32).to_le_bytes());
    o.extend_from_slice(&(if fits { ty } else { 255 }).to_le_bytes());
    if !fits {
        out(handlep, &o)?;
        return Err(-EOVERFLOW);
    }
    o.extend_from_slice(fh);
    out(handlep, &o)?;
    Ok(0)
}

/// open_by_handle_at の mount_fd に渡せる、pidfs と nsfs の根 (Linux 6.17 から。口を 1 つも持っていなくても開ける)
const FD_PIDFS_ROOT: i64 = -10002;
const FD_NSFS_ROOT: i64 = -10003;

/// open_by_handle_at(mount_fd, handle, flags) (Linux の fs/fhandle.c の handle_to_path と do_handle_open): handle を読み
/// (EFAULT)、handle_bytes が 0 か 128 をこえる・種類が負か知らない印は EINVAL、mount_fd (AT_FDCWD はいまのディレクトリ。
/// なければ EBADF)、CAP_DAC_READ_SEARCH がなければ EPERM。mount_fd のあるマウントのファイルシステムで解き (できなければ
/// ESTALE。FILEID_IS_DIR の印でディレクトリでなくても)、ふつうの open のように開く (リンクは O_PATH でなければ ELOOP)。
/// 開いたものにつけるパスは、根から見つけたもの (tmpfs)、パスの覚え、ディレクトリなら .. をたどったもの。ふつうの
/// ファイルで見つからなければマウントの根 (Linux のつながっていない dentry のかわり: dirfd にはならないので名前は引かない)
pub fn open_by_handle_at(mountfd: i64, handlep: usize, flags: u64) -> R {
    let mut hdr = [0u8; 8];
    proc::current().pt().copy_in(&mut hdr, handlep).ok_or(-EFAULT)?;
    let bytes = u32::from_le_bytes(hdr[..4].try_into().unwrap());
    let ty = i32::from_le_bytes(hdr[4..].try_into().unwrap());
    if bytes == 0 || bytes > MAX_HANDLE_SZ || ty < 0 || ty & !0xffff & !(FILEID_IS_CONNECTABLE | FILEID_IS_DIR) != 0 {
        return Err(crate::why::inval());
    }
    let (mut pidfs, mut nsfs) = (mountfd == FD_PIDFS_ROOT, mountfd == FD_NSFS_ROOT);
    let anchor = if mountfd == AT_FDCWD {
        Some(proc::current().files().cwd())
    } else if pidfs || nsfs {
        None
    } else {
        let f = file_of(mountfd as u64)?;
        let b = f.borrow();
        match &b.kind {
            Kind::Inode(i, p) => {
                nsfs = crate::ns::is_nsfs(i);
                Some(String::from(p.here().trim_start_matches('/')))
            }
            k => {
                pidfs = matches!(k, Kind::PidFd(_));
                None
            }
        }
    };
    // pidfs と nsfs は、だれでも (見えるものだけ。それは解くときに)
    if pidfs || nsfs {
        if pidfs {
            crate::pidfd::handle_flags(flags as u32)?;
        }
        let mut fh = vec![0u8; bytes as usize];
        proc::current().pt().copy_in(&mut fh, handlep + 8).ok_or(-EFAULT)?;
        if pidfs {
            return crate::pidfd::from_handle(ty, &fh, flags as u32);
        }
        let (name, ino) = crate::ns::from_handle(ty, &fh)?;
        return open_found(Ok((Spot::nowhere(name), ino)), open_flags(flags)? & !(O_CREAT | O_EXCL | O_TMPFILE), 0);
    }
    if !cred::current().capable(cred::CAP_DAC_READ_SEARCH) {
        return Err(-cred::EPERM);
    }
    let mut fh = vec![0u8; bytes as usize];
    proc::current().pt().copy_in(&mut fh, handlep + 8).ok_or(-EFAULT)?;
    let anchor = anchor.ok_or(-ESTALE)?;
    let (mnt, root) = vfs::mount_root_of(&anchor).ok_or(-ESTALE)?;
    let (ino, rel) = root.decode_fh(&root, ty & 0xffff, &fh)?;
    let dir = ino.meta().is_dir();
    if ty & FILEID_IS_DIR != 0 && !dir {
        return Err(-ESTALE);
    }
    let full = match rel {
        Some(r) => vfs::name_of(mnt, &r),
        None => handle_path(mnt, &root, &ino, dir).ok_or(-ESTALE)?,
    };
    let flags = open_flags(flags)?;
    if ino.meta().mode & S_IFMT == vfs::S_IFLNK && flags & O_PATH == 0 {
        return Err(-vfs::ELOOP);
    }
    open_found(Ok((Spot::new(full), ino)), flags & !(O_CREAT | O_EXCL | O_TMPFILE), 0)
}

/// open_by_handle_at で開いたものにつけるパス (先頭 / なし): パスの覚えにあって、いまもそこをさすもの。でなければ
/// ディレクトリは .. をたどってマウントの根まで (親の中の名前は番号でさがす)。ふつうのファイルはマウントの根
fn handle_path(mnt: u32, root: &InodeRef, ino: &InodeRef, dir: bool) -> Option<String> {
    if let Some(p) = vfs::path_of_id(ino.id()) {
        let p = String::from(p.trim_start_matches('/'));
        if vfs::mount_of(&p).0 == mnt as u64 && vfs::resolve("", &p, false).is_ok_and(|i| i.id() == ino.id()) {
            return Some(p);
        }
    }
    if !dir {
        return Some(vfs::name_of(mnt, ""));
    }
    let mut names: Vec<String> = Vec::new();
    let mut cur = ino.clone();
    for _ in 0..256 {
        if cur.id() == root.id() {
            names.reverse();
            return Some(vfs::name_of(mnt, &names.join("/")));
        }
        let parent = cur.lookup("..").ok()?;
        let name = parent.readdir().ok()?.into_iter().find(|e| e.ino == cur.id().1 && e.name != "." && e.name != "..")?.name;
        names.push(name);
        cur = parent;
    }
    None
}

/// LSM の mount (security_sb_mount。AppArmor の apparmor_sb_mount: 決まりのあるプロセスだけ)。remount、bind、伝わり方、
/// move、新しいマウントのどれかで、見るものとフラグを分ける (aa_remount、aa_bind_mount、aa_mount_change_type、
/// aa_move_mount_old、aa_new_mount)。from は bind と move のもと (たどったもの)
fn lsm_mount(flags: u64, full: &str, dir: bool, from: Option<&Result<(Spot, InodeRef), i64>>, src: Option<&str>, fstype: Option<&str>, data: Option<&str>) -> Result<(), i64> {
    use crate::security as lsm;
    if !lsm::path_mediated() {
        return Ok(());
    }
    // AA_MS_IGNORE_MASK (MS_KERNMOUNT MS_NOSEC MS_BORN MS_ACTIVE)
    let flags = flags & !((1 << 22) | (1 << 28) | (1 << 29) | (1 << 30));
    let name = lsm::path_name(full, dir);
    let named = |(at, i): &(Spot, InodeRef)| lsm::path_name(&at.here(), i.meta().is_dir());
    if flags & MS_REMOUNT != 0 {
        lsm::sb_mount(&name, None, None, flags, data)
    } else if flags & MS_BIND != 0 {
        let flags = flags & (MS_REC | MS_BIND);
        match from {
            Some(Ok(s)) => lsm::sb_mount(&name, Some(&named(s)), None, flags, None),
            Some(Err(e)) if src.is_some_and(|s| !s.is_empty()) => Err(lsm::sb_mount_error(flags, *e)),
            _ => Err(crate::why::inval()),
        }
    } else if flags & MS_PROPAGATION != 0 {
        lsm::sb_mount(&name, None, None, flags & (MS_REC | MS_SILENT | MS_PROPAGATION), None)
    } else if flags & MS_MOVE != 0 {
        match from {
            Some(Ok(s)) => lsm::sb_mount(&name, Some(&named(s)), None, MS_MOVE, None),
            Some(Err(e)) => Err(*e),
            None => Err(crate::why::inval()),
        }
    } else {
        // 知らない fs の種類は ENODEV (get_fs_type)。aios の fs にデバイスの要るもの (FS_REQUIRES_DEV) やバイナリの
        // データのものはない
        if fstype.is_some_and(|t| !vfs::has_filesystem(t)) {
            return Err(-19);
        }
        lsm::sb_mount(&name, src, fstype, flags, data)
    }
}

pub fn fchdir(fd: u64) -> R {
    let f = file_of(fd)?;
    let (path, ino) = match &f.borrow().kind {
        Kind::Inode(i, p) if i.meta().is_dir() => (p.here().into_owned(), i.clone()),
        _ => return Err(-ENOTDIR),
    };
    if let Some(r) = ino.access(PX) {
        r?;
    }
    crate::home::may_hold(&path, 1)?;
    proc::current().files().set_cwd_at(vfs::cwd_name(path, &ino), Some(ino));
    Ok(0)
}


const POLLIN: i16 = 0x1;
const POLLOUT: i16 = 0x4;
const POLLERR: i16 = 0x8;
const POLLHUP: i16 = 0x10;
const POLLNVAL: i16 = 0x20;

/// ppoll(fds, nfds, timeout) (シグナルマスクは syscall.rs で signal::wait_mask)
pub fn ppoll(fds: usize, nfds: usize, tmo: usize) -> R {
    let deadline = if tmo == 0 {
        None
    } else {
        Some(proc::timeout_at(crate::syscall::read_valid_timespec(tmo)?))
    };
    poll_until(fds, nfds, deadline)
}

/// poll を、期限 (起動からの ns。None はいつまでも) まで。数は RLIMIT_NOFILE まで (Linux の do_sys_poll)
pub fn poll_until(fds: usize, nfds: usize, deadline: Option<u64>) -> R {
    if nfds > proc::current().files().nofile {
        return Err(crate::why::inval());
    }
    let mut raw = crate::heap::try_vec(nfds * 8, true)?;
    proc::current().pt().copy_in(&mut raw, fds).ok_or(-EFAULT)?;
    let peek = deadline.is_some_and(|d| d <= crate::timer::uptime_ns());
    let (_watch, poller) = poll_watch(peek, (0..nfds).map(|i| i32::from_le_bytes(raw[i * 8..i * 8 + 4].try_into().unwrap())));
    let mut fsp = FsPoll::new(peek);
    loop {
        let mut count = 0;
        for i in 0..nfds {
            if i % POLL_BATCH == POLL_BATCH - 1 {
                poller.give_way();
            }
            let e = &mut raw[i * 8..i * 8 + 8];
            let fd = i32::from_le_bytes(e[0..4].try_into().unwrap());
            let events = i16::from_le_bytes(e[4..6].try_into().unwrap());
            let mut rev = 0i16;
            if fd >= 0 {
                match proc::current().files().get(fd as u64).cloned() {
                    None => rev = POLLNVAL,
                    // O_PATH の fd は poll に使えない (Linux の fdget)
                    Some(f) if f.borrow().flags & file::O_PATH != 0 => rev = POLLNVAL,
                    Some(f) => {
                        // ファイルシステムに聞くもの (FUSE): 聞くビットは頼まれたものと ERR と HUP (Linux の do_pollfd)
                        let want = events as u16 as u32 | 0x18;
                        if let Some(m) = fsp.ask(&f, want, count, &poller) {
                            rev = (m & want) as u16 as i16;
                            e[6..8].copy_from_slice(&rev.to_le_bytes());
                            if rev != 0 {
                                count += 1;
                            }
                            continue;
                        }
                        // Linux と同じビットがわかるものは、そのうち頼まれたもの (と、いつも POLLERR と POLLHUP)
                        if let Some(m) = f.borrow().poll_mask() {
                            rev = (m & (events as u16 as u32 | 0x18)) as u16 as i16;
                            e[6..8].copy_from_slice(&rev.to_le_bytes());
                            if rev != 0 {
                                f.borrow().poll_shown();
                                count += 1;
                            }
                            continue;
                        }
                        let (r, w, hup) = f.borrow().readiness();
                        if r {
                            rev |= events & POLLIN;
                        }
                        if w {
                            rev |= events & POLLOUT;
                        }
                        if hup {
                            rev |= POLLHUP | (events & POLLOUT != 0).then_some(POLLERR).unwrap_or(0);
                        }
                    }
                }
            }
            e[6..8].copy_from_slice(&rev.to_le_bytes());
            if rev != 0 {
                count += 1;
            }
        }
        let expired = deadline.is_some_and(|d| crate::timer::uptime_ns() >= d);
        if count > 0 || expired {
            out(fds, &raw)?;
            return Ok(count);
        }
        if fsp.next_pass() {
            continue;
        }
        poller.sleep(deadline.unwrap_or(0))?;
    }
}

/// poll と select で、これだけ見るたびに、大きなロックをゆずるか見る (proc::give_way)
const POLL_BATCH: usize = 256;
const POLL_KEYS: usize = 32768;

/// poll と select で待つ用意: 見る前に、fds みなに印をつけて (file::PollWatch)、起こす印を集める (どれかわからないものがあれば、
/// 何でも起こしてもらう。印が POLL_KEYS より多くなるときも: 並べて POLLING に入れるあいだは、ゆずれない)。peek (タイムアウト 0 ののぞき見) は待たないので、何もしない
fn poll_watch(peek: bool, fds: impl Iterator<Item = i32>) -> (file::PollWatch, proc::Poller) {
    let (mut watch, mut keys) = (file::PollWatch::new(), Some(alloc::vec::Vec::new()));
    for (i, fd) in fds.enumerate().take_while(|_| !peek) {
        if i % POLL_BATCH == POLL_BATCH - 1 {
            proc::give_way();
        }
        let Some(f) = proc::current().files().get(fd as i64 as u64).filter(|_| fd >= 0) else { continue };
        watch.add(f);
        keys = keys.zip(f.borrow().poll_keys()).map(|(mut v, k)| {
            v.extend(k);
            v
        });
        keys = keys.filter(|k| k.len() <= POLL_KEYS);
    }
    (watch, proc::Poller::new(keys))
}

/// poll と select で、ファイルシステムに聞くもの (FUSE: Inode::polls) を聞く。1 回目の見回りで、何か見つかる前に
/// 聞いたものは待つ人になる (Linux の poll_wait は 1 回目だけで、見つかったら _qproc を NULL に。タイムアウト 0 なら
/// はじめから NULL)。待つ人はシステムコールの終わりまで
struct FsPoll {
    first: bool,
    peek: bool,
    waiters: alloc::vec::Vec<vfs::PollWaiter>,
    /// この見回りで聞いたものと、聞く前に起こされていた回数
    asked: alloc::vec::Vec<(InodeRef, u64)>,
}

impl FsPoll {
    fn new(peek: bool) -> Self {
        FsPoll { first: true, peek, waiters: alloc::vec::Vec::new(), asked: alloc::vec::Vec::new() }
    }

    /// f がファイルシステムに聞くものなら聞いて、いまのビット (眠る: f は借りずに)。found はこの見回りで見つけた数
    fn ask(&mut self, f: &FileRef, events: u32, found: i64, poller: &proc::Poller) -> Option<u32> {
        let ino = f.borrow().fs_poll()?;
        // 答えを待って眠るので、もう見たものが、そのあいだに変わるかもしれない
        poller.watch();
        if self.first && !self.peek && found == 0 {
            self.waiters.push(vfs::PollWaiter::new(&ino));
        }
        let wakes = ino.poll_wakes().map_or(0, |w| w.1);
        let m = ino.poll(events);
        self.asked.push((ino, wakes));
        Some(m)
    }

    /// 見回りの終わり: 聞いているあいだに起こされていたら true (眠らずにもう 1 回: Linux の poll_wqueues の triggered)
    fn next_pass(&mut self) -> bool {
        self.first = false;
        let woken = self.asked.iter().any(|(i, w)| i.poll_wakes().is_some_and(|n| n.1 != *w));
        self.asked.clear();
        woken
    }
}

/// pselect6(nfds, readfds, writefds, exceptfds, timeout, sigmask): ppoll と同じ待ち方を fd_set (ビットの並び) で。
/// 読める = データがあるか相手が閉じた、書ける = 書けるか相手が閉じた。例外 (帯域外データ) はないので空にする。
/// sigmask は ppoll と同じく signal::wait_mask で。aios がえらんだちがい (select-ebadf): nfds までに開いていない fd の
/// ビットがあれば、fd_set の大きさ (1024) までのどの番号でも EBADF (POSIX)。Linux は fd の表の大きさ (はじめは 64) より先のビットを見ずにすてる
/// (select(2) の BUGS)
pub fn pselect6(nfds: usize, rd: usize, wr: usize, ex: usize, tmo: usize) -> R {
    let deadline = if tmo == 0 {
        None
    } else {
        Some(proc::timeout_at(crate::syscall::read_valid_timespec(tmo)?))
    };
    select_until(nfds, rd, wr, ex, deadline)
}

/// select を、期限 (起動からの ns。None はいつまでも) まで
pub fn select_until(nfds: usize, rd: usize, wr: usize, ex: usize, deadline: Option<u64>) -> R {
    if (nfds as i32) < 0 {
        return Err(crate::why::inval());
    }
    // fd_set の大きさ (1024) より先は、fd の表の大きさまで (Linux の core_sys_select)
    let nfds = (nfds as i32 as usize).min(proc::current().files().fds.len().next_multiple_of(64).max(1024));
    let bytes = nfds.div_ceil(64) * 8;
    let load = |va: usize| -> Result<alloc::vec::Vec<u8>, i64> {
        let mut b = vec![0u8; bytes];
        if va != 0 {
            proc::current().pt().copy_in(&mut b, va).ok_or(-EFAULT)?;
        }
        Ok(b)
    };
    let (want_r, want_w, want_e) = (load(rd)?, load(wr)?, load(ex)?);
    let bit = |b: &[u8], i: usize| b[i / 8] & (1 << (i % 8)) != 0;
    let wanted = |i: &usize| bit(&want_r, *i) || bit(&want_w, *i) || bit(&want_e, *i);
    let peek = deadline.is_some_and(|d| d <= crate::timer::uptime_ns());
    let (_watch, poller) = poll_watch(peek, (0..nfds).filter(wanted).map(|i| i as i32));
    let mut fsp = FsPoll::new(peek);
    loop {
        let (mut got_r, mut got_w, mut got_e) = (vec![0u8; bytes], vec![0u8; bytes], vec![0u8; bytes]);
        let mut count = 0;
        for i in 0..nfds {
            if i % POLL_BATCH == POLL_BATCH - 1 {
                poller.give_way();
            }
            let (r_, w_, e_) = (bit(&want_r, i), bit(&want_w, i), bit(&want_e, i));
            if !r_ && !w_ && !e_ {
                continue;
            }
            let f = proc::current().files().get(i as u64).cloned().ok_or(-EBADF)?;
            if f.borrow().flags & file::O_PATH != 0 {
                return Err(-EBADF);
            }
            // Linux と同じビットがわかるもの: 読める = POLLIN_SET (IN、RDNORM、RDBAND、HUP、ERR)、書ける = POLLOUT_SET
            // (OUT、WRNORM、WRBAND、ERR)、例外 = POLLEX_SET (PRI、NVAL)。ファイルシステムに聞くもの (FUSE) に聞くビットは、
            // POLLEX_SET と、読むなら POLLIN_SET、書くなら POLLOUT_SET (Linux の wait_key_set)
            const IN_SET: u32 = 0x1 | 0x40 | 0x80 | 0x10 | 0x8;
            const OUT_SET: u32 = 0x4 | 0x100 | 0x200 | 0x8;
            const EX_SET: u32 = 0x2 | 0x20;
            let key = EX_SET | if r_ { IN_SET } else { 0 } | if w_ { OUT_SET } else { 0 };
            let mask = match fsp.ask(&f, key, count, &poller) {
                Some(m) => Some(m),
                None => f.borrow().poll_mask(),
            };
            if let Some(m) = mask {
                let before = count;
                for (want, set, got) in [(r_, IN_SET, &mut got_r), (w_, OUT_SET, &mut got_w), (e_, EX_SET, &mut got_e)] {
                    if want && m & set != 0 {
                        got[i / 8] |= 1 << (i % 8);
                        count += 1;
                    }
                }
                if count > before {
                    f.borrow().poll_shown();
                }
                continue;
            }
            if !r_ && !w_ {
                continue;
            }
            let (r, w, hup) = f.borrow().readiness();
            if r_ && (r || hup) {
                got_r[i / 8] |= 1 << (i % 8);
                count += 1;
            }
            if w_ && (w || hup) {
                got_w[i / 8] |= 1 << (i % 8);
                count += 1;
            }
        }
        let expired = deadline.is_some_and(|d| crate::timer::uptime_ns() >= d);
        if count > 0 || expired {
            for (va, b) in [(rd, &got_r), (wr, &got_w), (ex, &got_e)] {
                if va != 0 {
                    out(va, b)?;
                }
            }
            return Ok(count);
        }
        if fsp.next_pass() {
            continue;
        }
        poller.sleep(deadline.unwrap_or(0))?;
    }
}

/// FIFO の inode ごとのパイプ (誰かが開いている間だけ生きている) と、つぎに掃く数 (均せば 1 つに O(1))
#[allow(clippy::type_complexity)]
static FIFOS: crate::cell::Bkl<(BTreeMap<(usize, u64), alloc::rc::Weak<crate::file::PipeCell>>, usize)> = crate::cell::Bkl::new((BTreeMap::new(), 64));

fn fifo_pipe(ino: &InodeRef) -> Result<alloc::rc::Rc<crate::file::PipeCell>, i64> {
    let (fifos, sweep) = FIFOS.get();
    if let Some(p) = fifos.get(&ino.id()).and_then(|w| w.upgrade()) {
        return Ok(p);
    }
    let p = Pipe::empty()?;
    if fifos.len() >= *sweep {
        fifos.retain(|_, w| w.strong_count() > 0);
        *sweep = (fifos.len() * 2).max(64);
    }
    fifos.insert(ino.id(), alloc::rc::Rc::downgrade(&p));
    Ok(p)
}

pub fn pipe_in(f: &FileRef) -> Option<alloc::rc::Rc<crate::file::PipeCell>> {
    match &f.borrow().kind {
        Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) => Some(p.clone()),
        _ => None,
    }
}

/// Linux の MAX_RW_COUNT: 1 回の読み書きの上限 (INT_MAX をページでそろえたもの)
pub const MAX_RW_COUNT: usize = 0x7fff_f000;

/// Linux の rw_verify_area の位置のしらべ: 長さが負 (ssize_t として) か、位置が負か、位置 + 長さがあふれたら EINVAL
pub fn verify_pos(pos: i64, len: usize) -> Result<(), i64> {
    if (len as i64) < 0 || pos < 0 || pos.checked_add(len as i64).is_none() {
        return Err(crate::why::inval());
    }
    Ok(())
}

/// 読み手のいないパイプに書こうとした: SIGPIPE (sysfile::write と同じ)
pub fn sigpipe() {
    let info = crate::signal::SigInfo::from(crate::signal::SI_KERNEL);
    crate::signal::send_thread(proc::current(), crate::signal::SIGPIPE, info);
}

/// close_range(first, last, flags): まとめて閉じる (Linux 7.4 の fs/file.c と同じ)。first と last は unsigned int。
///   CLOSE_RANGE_UNSHARE: 分けている fd の表 (CLONE_FILES のスレッド) なら、先に自分のものにする
///   CLOSE_RANGE_CLOEXEC: 閉じずに FD_CLOEXEC の印をつける
///   CLOSE_RANGE_EXCEPT (7.4): 範囲の外のものに (範囲は残すもの)
///   CLOSE_RANGE_CLOEXEC_ONLY (7.4): FD_CLOEXEC の印のあるものだけ閉じる (CLOEXEC とはいっしょに使えない)
/// 閉じるのは大きい番号から (7.4 の __range_close と close_files)。知らない印は EINVAL (前は見ずに閉じていた)
pub fn close_range(first: u64, last: u64, flags: u64) -> R {
    const UNSHARE: u32 = 1 << 1;
    const CLOEXEC: u32 = 1 << 2;
    const EXCEPT: u32 = 1 << 3;
    const CLOEXEC_ONLY: u32 = 1 << 4;
    let (first, last, flags) = (first as u32 as usize, last as u32 as usize, flags as u32);
    if flags & !(UNSHARE | CLOEXEC | EXCEPT | CLOEXEC_ONLY) != 0 || (flags & CLOEXEC != 0 && flags & CLOEXEC_ONLY != 0) || first > last {
        return Err(crate::why::inval());
    }
    let p = proc::current();
    if flags & UNSHARE != 0 && p.files.as_ref().is_some_and(|f| !f.private()) {
        p.own_files()?;
    }
    let except = flags & EXCEPT != 0;
    let mut i = 0;
    // 小さい番号から、少しずつ (Linux の __range_close も、1 つごとに表のロックを放す)。とちゅうで表が伸びたり縮んだりしてもよい
    while i < p.files().fds.len() {
        let files = p.files();
        let mut closed = Vec::new();
        for i in i..(i + proc::FD_BATCH).min(files.fds.len()) {
            if (first..=last).contains(&i) == except {
                continue;
            }
            let Some(f) = files.fds[i].as_mut() else { continue };
            if flags & CLOEXEC != 0 {
                f.cloexec = true;
            } else if flags & CLOEXEC_ONLY == 0 || f.cloexec {
                closed.extend(files.set(i, None));
            }
        }
        // 閉じたものの FLUSH (表を変えてから。答えは見ない)
        for f in &closed {
            let _ = flush_closed(Some(&f.file));
        }
        drop(closed);
        i += proc::FD_BATCH;
        proc::fd_batch(i - 1);
    }
    Ok(0)
}

/// dirfd + path を引いて (本当のパス, inode)
/// execveat の開くもの (Linux の do_open_execat の do_file_open): 名前が空なら fd そのもの (O_PATH も。ふつうのファイルで
/// なければ exec のたしかめで EACCES)、ほかは dirfd から。follow でなければ終わりのシンボリックリンクは ELOOP
pub fn exec_open(dirfd: i64, path: &str, follow: bool) -> Result<(String, InodeRef), i64> {
    const ELOOP: i64 = 40;
    const EACCES: i64 = 13;
    let (p, i) = if path.is_empty() {
        if dirfd == AT_FDCWD {
            let cwd = proc::current().files().cwd();
            (cwd.clone(), vfs::cwd_inode(&cwd)?)
        } else {
            let f = file_of(dirfd as u64)?;
            let b = f.borrow();
            match &b.kind {
                Kind::Inode(i, p) => (p.here().into_owned(), i.clone()),
                _ => return Err(-EACCES),
            }
        }
    } else {
        match base_ino(dirfd, path)? {
            Some((dir, dir_path)) => vfs::lookup_at(&dir, &dir_path, path, follow)?,
            None => vfs::lookup(&proc::current().files().cwd(), path, follow)?,
        }
    };
    if !follow && i.meta().mode & vfs::S_IFMT == vfs::S_IFLNK {
        return Err(-ELOOP);
    }
    Ok((p, i))
}

// ---- 拡張属性 (Linux の fs/xattr.c と commoncap の inode_setxattr / removexattr) ----

const XATTR_SIZE_MAX: usize = 65536;
const XATTR_LIST_MAX: usize = 65536;
const E2BIG: i64 = 7;
const XA_ENODATA: i64 = 61;

/// 名前を写す (Linux の import_xattr_name: 0 バイトと 256 バイト以上は ERANGE、読めなければ EFAULT)
fn xattr_name(p: usize) -> Result<String, i64> {
    let pt = proc::current().pt();
    match pt.copy_in_str(p, 255) {
        Some(b) if !b.is_empty() => Ok(String::from_utf8_lossy(&b).into_owned()),
        Some(_) => Err(-ERANGE),
        None => {
            let mut b = [0u8; 1];
            if pt.copy_in(&mut b, p).is_none() { Err(-EFAULT) } else { Err(-ERANGE) }
        }
    }
}

/// Linux の xattr_permission: 書くなら変えられないファイル (chattr +i / +a) は EPERM。security.* と system.* は VFS
/// では見ない。trusted.* は CAP_SYS_ADMIN (なければ書くのは EPERM、読むのは ENODATA)。user.* はふつうのファイルと
/// ディレクトリとソケットだけ (ほかは EPERM / ENODATA)、sticky なディレクトリとソケットに書くのは持ち主か CAP_FOWNER。
/// それから inode の許し (EACCES)
fn xattr_permission(ino: &Xt, name: &str, write: bool) -> Result<(), i64> {
    let c = cred::current();
    let m = ino.meta();
    if write && ino.guard_flags() != 0 {
        return Err(-cred::EPERM);
    }
    if name.starts_with("security.") || name.starts_with("system.") {
        return Ok(());
    }
    if name.starts_with("trusted.") {
        if !c.capable(cred::CAP_SYS_ADMIN) {
            return Err(if write { -cred::EPERM } else { -XA_ENODATA });
        }
        return Ok(());
    }
    if name.starts_with("user.") {
        let t = m.mode & S_IFMT;
        if t != vfs::S_IFREG && t != vfs::S_IFDIR && t != vfs::S_IFSOCK {
            return Err(if write { -cred::EPERM } else { -XA_ENODATA });
        }
        let owner_only = t == vfs::S_IFSOCK || (t == vfs::S_IFDIR && m.mode & 0o1000 != 0);
        if owner_only && write && m.uid != c.fsuid && !c.capable(cred::CAP_FOWNER) {
            return Err(-cred::EPERM);
        }
    }
    if !c.may(&m, if write { PW } else { PR }, false) {
        return Err(-13);
    }
    Ok(())
}

/// security.* を変える・消す許し (commoncap): security.capability は CAP_SETFCAP (ユーザーの namespace の中なら、持ち主と
/// 組が写っているファイルだけ: capable_wrt_inode_uidgid)、ほかは (はじめの namespace の) CAP_SYS_ADMIN
fn xattr_security(name: &str, ino: &Xt) -> Result<(), i64> {
    if !name.starts_with("security.") {
        return Ok(());
    }
    let c = cred::current();
    let ok = if name == crate::cred::FCAPS { c.capable_wrt(&ino.meta(), cred::CAP_SETFCAP) } else { c.capable(cred::CAP_SYS_ADMIN) };
    if !ok {
        return Err(-cred::EPERM);
    }
    Ok(())
}

/// xattr の相手: inode か、inode のない fd (パイプとソケット: Linux の pipefs と sockfs の inode)。inode のないものは
/// 持ち主と許可と、ソケットなら FileOps (sockfs の拡張属性: sock_xattrs)。パイプは拡張属性を持たない (IOP_XATTR が
/// ない: EOPNOTSUPP、一覧は空)。名前つきのパイプ (FIFO) の fd はそのファイルシステムの inode (Linux の FIFO の file の
/// f_inode: user.* は書くと EPERM、読むと ENODATA)
enum Xt {
    Ino(InodeRef),
    Anon(vfs::Meta, Option<alloc::rc::Rc<dyn file::FileOps>>),
    /// pidfd (Linux の pidfs の inode)
    Pid(vfs::Meta, u32),
}

impl Xt {
    fn meta(&self) -> vfs::Meta {
        match self {
            Xt::Ino(i) => i.meta(),
            Xt::Anon(m, _) | Xt::Pid(m, _) => *m,
        }
    }

    fn guard_flags(&self) -> u32 {
        match self {
            Xt::Ino(i) => i.guard_flags(),
            _ => 0,
        }
    }

    fn posix_acl(&self) -> bool {
        matches!(self, Xt::Ino(i) if i.posix_acl())
    }

    fn break_deleg(&self) -> Result<(), i64> {
        match self {
            Xt::Ino(i) => break_deleg(i),
            _ => Ok(()),
        }
    }

    fn get_acl(&self, kind: usize) -> Result<Option<vfs::acl::Acl>, i64> {
        match self {
            Xt::Ino(i) => i.get_acl(kind),
            _ => Ok(None),
        }
    }

    fn set_acl(&self, kind: usize, acl: Option<&vfs::acl::Acl>) -> Result<(), i64> {
        match self {
            Xt::Ino(i) => i.set_acl(kind, acl),
            _ => Err(-vfs::EOPNOTSUPP),
        }
    }

    /// ソケットの拡張属性で f を (ソケットでなければ None)
    fn sock<T>(&self, f: impl FnOnce(&mut crate::vfs::SockXattrs, &str) -> T) -> Option<T> {
        let Xt::Anon(_, Some(o)) = self else { return None };
        let mut f = Some(f);
        let mut r = None;
        o.sock_xattrs(&mut |x, p| r = f.take().map(|f| f(x, p)));
        r
    }

    /// 引くか変える (change) 前に、ブロックを読んでおく
    fn ready(&self, change: bool) {
        if let Xt::Ino(i) = self {
            i.ready(vfs::Soon::Xattr(change));
        }
    }

    fn getxattr(&self, name: &str) -> Result<Vec<u8>, i64> {
        match self {
            Xt::Ino(i) => i.getxattr(name),
            Xt::Pid(_, p) => crate::pidfd::getxattr(*p, name),
            Xt::Anon(..) => self.sock(|x, p| x.get(name, p)).unwrap_or(Err(-vfs::EOPNOTSUPP)),
        }
    }

    fn setxattr(&self, name: &str, value: Option<&[u8]>, flags: u32) -> Result<(), i64> {
        match self {
            Xt::Ino(i) => i.setxattr(name, value, flags),
            Xt::Pid(_, p) => crate::pidfd::setxattr(*p, name, value, flags),
            Xt::Anon(..) => self.sock(|x, _| x.set(name, value, flags)).unwrap_or(Err(-vfs::EOPNOTSUPP)),
        }
    }

    fn listxattr(&self) -> Result<Vec<String>, i64> {
        match self {
            Xt::Ino(i) => i.listxattr(),
            Xt::Pid(_, p) => Ok(crate::pidfd::listxattr(*p)),
            Xt::Anon(..) => Ok(self.sock(|x, _| x.names()).unwrap_or_default()),
        }
    }

    fn getxattr_sized(&self, name: &str, size: usize) -> Option<Result<(usize, Vec<u8>), i64>> {
        match self {
            Xt::Ino(i) => i.getxattr_sized(name, size),
            _ => None,
        }
    }

    fn listxattr_sized(&self, size: usize) -> Option<Result<(usize, Vec<u8>), i64>> {
        match self {
            Xt::Ino(i) => i.listxattr_sized(size),
            _ => None,
        }
    }
}

/// 開いているものの Xt (xattr_target)
fn xattr_file(f: &FileRef) -> Result<Xt, i64> {
    use core::sync::atomic::Ordering::Relaxed;
    let mut m = vfs::Meta::default();
    if let Some((i, _)) = f.borrow().node() {
        return Ok(Xt::Ino(i.clone()));
    }
    if let Kind::PidFd(p) = f.borrow().kind {
        let s = f.borrow().stat();
        (m.mode, m.uid, m.gid) = (vfs::S_IFREG | s.mode & 0o7777, s.uid, s.gid);
        return Ok(Xt::Pid(m, p));
    }
    let sock = match &f.borrow().kind {
        Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) => {
            (m.mode, m.uid, m.gid) = (vfs::S_IFIFO | p.perm.load(Relaxed), p.uid.load(Relaxed), p.gid.load(Relaxed));
            None
        }
        Kind::Ops(o) if let Some((uid, gid, mode)) = o.owner_mode() => {
            (m.mode, m.uid, m.gid) = (vfs::S_IFSOCK | mode, uid, gid);
            Some(o.clone())
        }
        // 名前のない inode (inotify、eventfd ...: Linux の anon_inode_inode)。xattr はないが許しは見る
        _ if f.borrow().anon() => {
            let s = f.borrow().stat();
            (m.mode, m.uid, m.gid) = (s.mode, s.uid, s.gid);
            None
        }
        _ => return Err(crate::why::inval()),
    };
    Ok(Xt::Anon(m, sock))
}

/// xattr のシステムコールの相手: fd があればそれ (開いていないものと、f*xattr の O_PATH は EBADF。パイプとソケットと名前のない
/// inode のほかの、inode のないものは EINVAL)、なければ dirfd と path (flags の AT_SYMLINK_NOFOLLOW と
/// AT_EMPTY_PATH。/proc/self/fd/N が inode のないものなら、その fd と同じ)。write なら読むだけのマウントは EROFS。書くなら、そのもののパス (先頭 / なし: 変わった
/// ことの知らせ。xattr_changed) も
fn xattr_target(fd: Option<u64>, dirfd: i64, pathp: usize, flags: u64, write: bool) -> Result<(Xt, Option<String>), i64> {
    match fd {
        Some(fd) => {
            let f = file_of(fd)?;
            // xattrat の仲間 (AT_EMPTY_PATH) は O_PATH の fd でもよい (Linux 7.5 の fd_raw。f*xattr は EBADF)
            if f.borrow().flags & file::O_PATH != 0 && flags & AT_EMPTY_PATH == 0 {
                return Err(-EBADF);
            }
            if !write {
                return xattr_file(&f).map(|x| (x, None));
            }
            writable_file(&f)?;
            let full = f.borrow().node().map(|(_, p)| p.here().into_owned());
            xattr_file(&f).map(|x| (x, full))
        }
        // 書くなら、たどるのは 1 度 (Linux の filename_setxattr: たどってから mnt_want_write。2 度たどると FUSE の許しを
        // 2 度たずねる)
        None if write => {
            let path = xattr_path(pathp, flags)?;
            if flags & AT_SYMLINK_NOFOLLOW == 0 && !path.is_empty() && let Some(Ok(x)) = fd_link(dirfd, &path).map(|f| xattr_file(&f)) {
                return Ok((x, None));
            }
            let (at, ino) = target(dirfd, &path, flags)?;
            let full = at.here();
            vfs::check_writable(&full)?;
            Ok((Xt::Ino(ino), Some(full.into_owned())))
        }
        None => {
            let path = xattr_path(pathp, flags)?;
            if flags & AT_SYMLINK_NOFOLLOW == 0 && let Some(Ok(x)) = fd_link(dirfd, &path).map(|f| xattr_file(&f)) {
                return Ok((x, None));
            }
            at_path(dirfd, &path, flags).map(|i| (Xt::Ino(i), None))
        }
    }
}

/// 拡張属性が変わった (inotify の IN_ATTRIB)。full は変える前にたどったパス (xattr_target)
fn xattr_changed(full: Option<&str>, ino: &Xt) {
    if let Xt::Ino(i) = ino {
        attrib(full, i);
    }
}

/// setxattr、lsetxattr、fsetxattr、setxattrat (Linux と同じ順: flags、名前、大きさ (65536 をこえれば E2BIG)、値を写す、
/// それから相手、security.capability の形 (EINVAL) と CAP_SETFCAP、xattr_permission、security.* の許し、ファイルシステム)
pub fn setxattr(fd: Option<u64>, dirfd: i64, pathp: usize, at_flags: u64, namep: usize, value: usize, size: usize, flags: u64) -> R {
    if flags & !3 != 0 {
        return Err(crate::why::inval());
    }
    let name = xattr_name(namep)?;
    if size > XATTR_SIZE_MAX {
        return Err(-E2BIG);
    }
    let mut v = alloc::vec![0u8; size];
    if size != 0 {
        proc::current().pt().copy_in(&mut v, value).ok_or(-EFAULT)?;
    }
    let (ino, full) = xattr_target(fd, dirfd, pathp, at_flags, true)?;
    ino.ready(true);
    if let Some(k) = vfs::acl::kind(&name) {
        return set_acl(full.as_deref(), &ino, k, (size != 0).then_some(&v[..]));
    }
    if name == crate::cred::FCAPS && size != 0 {
        // vfs_caps の形 (Linux の validheader: 版 2 は 20 バイト、版 3 は 24。版 1 はつけられない)、CAP_SETFCAP、書く形
        // (Linux の cap_convert_nscap: ユーザーの namespace の中や版 3 は rootid を外の番号にした版 3)
        if !crate::cred::fcaps_valid(&v) {
            return Err(crate::why::inval());
        }
        let c = cred::current();
        if !c.capable_wrt(&ino.meta(), cred::CAP_SETFCAP) {
            return Err(-cred::EPERM);
        }
        v = crate::cred::fcaps_convert(c, &v)?;
    }
    xattr_permission(&ino, &name, true)?;
    // security.capability の CAP_SETFCAP は上で見た (Linux の cap_inode_setxattr は見ない)
    if !(name == crate::cred::FCAPS && size != 0) {
        xattr_security(&name, &ino)?;
    }
    ino.break_deleg()?;
    ino.setxattr(&name, Some(&v), flags as u32)?;
    xattr_changed(full.as_deref(), &ino);
    Ok(0)
}

/// system.posix_acl_access と _default を書く・消す (Linux の do_set_acl、vfs_set_acl、vfs_remove_acl と set_posix_acl):
/// 形 (呼ぶ人の namespace の id。版がちがえば EOPNOTSUPP、半端や知らない tag は EINVAL。頭だけなら消す)、変えられない
/// ファイルは EPERM、delegation をこわし、ACL を持たなければ EOPNOTSUPP、ディレクトリでないものの default は EACCES (消す
/// のは何もせずに 0)、持ち主か CAP_FOWNER でなければ EPERM、posix_acl_valid (EINVAL)、それからファイルシステム。
/// XATTR_CREATE と XATTR_REPLACE は見ない
fn set_acl(full: Option<&str>, ino: &Xt, kind: usize, v: Option<&[u8]>) -> R {
    let acl = match v {
        Some(v) => vfs::acl::from_xattr(v, &|u, id| if u { crate::ns::take_uid(id).ok() } else { crate::ns::take_gid(id).ok() })?,
        None => None,
    };
    if ino.guard_flags() != 0 {
        return Err(-cred::EPERM);
    }
    ino.break_deleg()?;
    if !ino.posix_acl() {
        return Err(-vfs::EOPNOTSUPP);
    }
    let m = ino.meta();
    if kind == 1 && m.mode & S_IFMT != vfs::S_IFDIR {
        if acl.is_some() {
            return Err(-cred::EACCES);
        }
    } else {
        if !cred::current().owns(&m) {
            return Err(-cred::EPERM);
        }
        if let Some(a) = &acl {
            vfs::acl::valid(a)?;
        }
        ino.set_acl(kind, acl.as_ref())?;
    }
    xattr_changed(full, ino);
    Ok(0)
}

/// getxattr、lgetxattr、fgetxattr、getxattrat (大きさ 0 は値の大きさ、小さければ ERANGE、65536 より大きい buf は 65536 に)
pub fn getxattr(fd: Option<u64>, dirfd: i64, pathp: usize, at_flags: u64, namep: usize, value: usize, size: usize) -> R {
    let name = xattr_name(namep)?;
    let (ino, _) = xattr_target(fd, dirfd, pathp, at_flags, false)?;
    ino.ready(false);
    // ACL は見せる形にしなおす (Linux の do_get_acl と vfs_get_acl: xattr_permission は見ない。持たない・シンボリック
    // リンクは EOPNOTSUPP、なければ ENODATA)
    if let Some(k) = vfs::acl::kind(&name) {
        if !ino.posix_acl() || ino.meta().mode & S_IFMT == vfs::S_IFLNK {
            return Err(-vfs::EOPNOTSUPP);
        }
        let a = ino.get_acl(k)?.ok_or(-XA_ENODATA)?;
        let v = vfs::acl::to_xattr(&a, &|u, id| if u { crate::ns::show_uid_raw(id) } else { crate::ns::show_gid_raw(id) });
        if size == 0 {
            return Ok(v.len() as i64);
        }
        let room = size.min(XATTR_SIZE_MAX);
        if v.len() > room {
            return Err(if room >= XATTR_SIZE_MAX { -E2BIG } else { -ERANGE });
        }
        out(value, &v)?;
        return Ok(v.len() as i64);
    }
    xattr_permission(&ino, &name, false)?;
    // 大きさのままファイルシステムに聞くもの (FUSE の GETXATTR: ERANGE もサーバーが)
    if let Some(r) = ino.getxattr_sized(&name, size.min(XATTR_SIZE_MAX)) {
        let (n, v) = r?;
        if size == 0 {
            return Ok(n as i64);
        }
        out(value, &v)?;
        return Ok(v.len() as i64);
    }
    let mut v = ino.getxattr(&name)?;
    // ファイルの capability は見せる形に (Linux の cap_inode_getsecurity)
    if name == crate::cred::FCAPS {
        v = crate::cred::fcaps_show(cred::current(), &v)?;
    }
    if size == 0 {
        return Ok(v.len() as i64);
    }
    let room = size.min(XATTR_SIZE_MAX);
    if v.len() > room {
        return Err(if room >= XATTR_SIZE_MAX { -E2BIG } else { -ERANGE });
    }
    out(value, &v)?;
    Ok(v.len() as i64)
}

/// listxattr、llistxattr、flistxattr、listxattrat: 名前を 0 で区切って。trusted.* は CAP_SYS_ADMIN のときだけ
pub fn listxattr(fd: Option<u64>, dirfd: i64, pathp: usize, at_flags: u64, list: usize, size: usize) -> R {
    let (ino, _) = xattr_target(fd, dirfd, pathp, at_flags, false)?;
    ino.ready(false);
    if let Some(r) = ino.listxattr_sized(size.min(XATTR_LIST_MAX)) {
        let (n, v) = r?;
        if size == 0 {
            return Ok(n as i64);
        }
        out(list, &v)?;
        return Ok(v.len() as i64);
    }
    let admin = cred::current().capable_noaudit(cred::CAP_SYS_ADMIN);
    let mut b = Vec::new();
    for n in ino.listxattr()? {
        if n.starts_with("trusted.") && !admin {
            continue;
        }
        b.extend_from_slice(n.as_bytes());
        b.push(0);
    }
    if size == 0 {
        return Ok(b.len() as i64);
    }
    let room = size.min(XATTR_LIST_MAX);
    if b.len() > room {
        return Err(if room >= XATTR_LIST_MAX { -E2BIG } else { -ERANGE });
    }
    out(list, &b)?;
    Ok(b.len() as i64)
}

/// removexattr、lremovexattr、fremovexattr、removexattrat (なければ ENODATA)
pub fn removexattr(fd: Option<u64>, dirfd: i64, pathp: usize, at_flags: u64, namep: usize) -> R {
    let name = xattr_name(namep)?;
    let (ino, full) = xattr_target(fd, dirfd, pathp, at_flags, true)?;
    ino.ready(true);
    if let Some(k) = vfs::acl::kind(&name) {
        return set_acl(full.as_deref(), &ino, k, None);
    }
    xattr_permission(&ino, &name, true)?;
    xattr_security(&name, &ino)?;
    ino.break_deleg()?;
    ino.setxattr(&name, None, 2)?;
    xattr_changed(full.as_deref(), &ino);
    Ok(0)
}

/// *xattrat の相手: AT_SYMLINK_NOFOLLOW と AT_EMPTY_PATH のほかは EINVAL。パスが空で AT_EMPTY_PATH で dirfd が 0 以上
/// なら fd として (Linux の path_setxattrat)
fn xattrat_fd(dirfd: i64, pathp: usize, at_flags: u64) -> Result<Option<u64>, i64> {
    if at_flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(crate::why::inval());
    }
    if at_flags & AT_EMPTY_PATH != 0 && dirfd >= 0 && (pathp == 0 || user_str(pathp).is_ok_and(|s| s.is_empty())) {
        return Ok(Some(dirfd as u64));
    }
    Ok(None)
}

/// *xattrat のパス: AT_EMPTY_PATH なら NULL でもよい (いまのディレクトリ。Linux の getname_maybe_null)
fn xattr_path(pathp: usize, at_flags: u64) -> Result<String, i64> {
    if pathp == 0 && at_flags & AT_EMPTY_PATH != 0 { Ok(String::new()) } else { user_str(pathp) }
}

/// struct xattr_args (value、size、flags: 16 バイト) を写す (大きさが 16 より小さければ EINVAL、4096 より大きければ
/// E2BIG、知らないところが 0 でなければ E2BIG)
fn xattr_args(p: usize, usize_: usize) -> Result<(usize, usize, u64), i64> {
    if usize_ < 16 {
        return Err(crate::why::inval());
    }
    if usize_ > 4096 {
        return Err(-E2BIG);
    }
    let mut b = alloc::vec![0u8; usize_];
    proc::current().pt().copy_in(&mut b, p).ok_or(-EFAULT)?;
    if b[16..].iter().any(|&x| x != 0) {
        return Err(-E2BIG);
    }
    Ok((u64::from_le_bytes(b[0..8].try_into().unwrap()) as usize, u32::from_le_bytes(b[8..12].try_into().unwrap()) as usize, u32::from_le_bytes(b[12..16].try_into().unwrap()) as u64))
}

pub fn setxattrat(dirfd: i64, pathp: usize, at_flags: u64, namep: usize, args: usize, usize_: usize) -> R {
    let fd = xattrat_fd(dirfd, pathp, at_flags)?;
    let (value, size, flags) = xattr_args(args, usize_)?;
    setxattr(fd, dirfd, pathp, at_flags, namep, value, size, flags)
}

pub fn getxattrat(dirfd: i64, pathp: usize, at_flags: u64, namep: usize, args: usize, usize_: usize) -> R {
    let fd = xattrat_fd(dirfd, pathp, at_flags)?;
    let (value, size, flags) = xattr_args(args, usize_)?;
    if flags != 0 {
        return Err(crate::why::inval());
    }
    getxattr(fd, dirfd, pathp, at_flags, namep, value, size)
}

pub fn listxattrat(dirfd: i64, pathp: usize, at_flags: u64, list: usize, size: usize) -> R {
    let fd = xattrat_fd(dirfd, pathp, at_flags)?;
    listxattr(fd, dirfd, pathp, at_flags, list, size)
}

pub fn removexattrat(dirfd: i64, pathp: usize, at_flags: u64, namep: usize) -> R {
    let fd = xattrat_fd(dirfd, pathp, at_flags)?;
    removexattr(fd, dirfd, pathp, at_flags, namep)
}
