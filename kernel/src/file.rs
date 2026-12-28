// 開いたファイル (fd の向こう側)
use crate::cell::StoreMb;
use crate::arch::abi;
use crate::tty::{self, TtyRef};
use crate::memlayout::PGSIZE;
use crate::vfs::{self, InodeRef, S_IFMT};
use crate::home::Spot;
use crate::proc;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use crate::cell::RefCell;

pub const EBADF: i64 = 9;
pub const EINVAL: i64 = 22;
pub const ESPIPE: i64 = 29;
pub const EPIPE: i64 = 32;
pub const ENOTDIR: i64 = 20;

pub const O_EXCL: u32 = 0o200;
pub const O_ACCMODE: u32 = 3;
pub const O_RDONLY: u32 = 0;
pub const O_WRONLY: u32 = 1;
pub const O_RDWR: u32 = 2;
pub const O_APPEND: u32 = 0o2000;
pub const O_NONBLOCK: u32 = 0o4000;
/// 場所だけ指す fd (読み書きはできない。Linux の FMODE_PATH)
pub const O_PATH: u32 = 0o10000000;
pub const O_NOCTTY: u32 = 0o400;

const S_IFIFO: u32 = 0o010000;

#[derive(Clone)]
pub enum Kind {
    /// 端末 (コンソールと、疑似端末の子の口)
    Tty(TtyRef),
    /// 疑似端末の親の口 (/dev/ptmx)
    PtyMaster(TtyRef),
    Null,
    Zero,
    Random,
    /// ファイルシステムの inode と、開いたときのパス (dirfd の基準に使う)
    Inode(InodeRef, Spot),
    PipeRead(Rc<PipeCell>),
    PipeWrite(Rc<PipeCell>),
    /// O_RDWR で開いた FIFO (読み書き両方の口)
    PipeRw(Rc<PipeCell>),
    /// なくても動くところのもの (epoll、eventfd、timerfd、inotify、装置: ディスクと区画、画面、キーボードやマウス、音、
    /// ソケット: AF_UNIX、AF_INET の TCP と UDP と ICMP と raw、AF_NETLINK ...): 中身とその操作 (Linux の file の private_data と f_op。file.rs は FileOps の関数で呼び、名前で呼ばない)
    Ops(Rc<dyn FileOps>),
    /// pidfd_open で開いたプロセス (終わると読める)
    PidFd(u32),
    /// seccomp の user notification の listener (SECCOMP_FILTER_FLAG_NEW_LISTENER。知らせが来ると読める)
    SeccompNotify(Rc<dyn crate::security::Listener>),
    /// landlock_create_ruleset の決まりの束 (中は landlock だけが知る)
    Landlock(Rc<dyn core::any::Any>),
}

/// fd を閉じた (Linux の fput から f_op->release のところ)。AF_UNIX なら、送られている途中のソケットの輪が残ったかも
/// しれないので、unix.rs の gc に知らせる (片づけるのはシステムコールの終わり: release_deferred)
pub fn closed(k: &Kind) {
    if let Kind::Ops(o) = k {
        o.on_close();
    }
}

/// システムコールの終わり (と、プロセスが終わって fd の表を落としたとき: force) に、閉じたあとの片づけ (AF_UNIX の gc:
/// aios がえらんだちがい unix-gc-now。main.rs が register_release_deferred で unix.rs の gc_check を置く)
#[inline]
pub fn release_deferred(force: bool) {
    crate::vfs::tidy();
    if let Some(f) = RELEASE_DEFERRED.val() {
        f(force);
    }
}

static RELEASE_DEFERRED: crate::cell::Early<Option<fn(bool)>> = crate::cell::Early::new(None);

/// プロセスの fd のほかで持たれているファイルをみな f に: AF_UNIX で送っている途中のもの、loop のもと、スワップファイル (main.rs が
/// on_each_kept でつなぐ)。プロセスの fd にもあるものは、2 度
pub fn each_kept(f: &mut dyn FnMut(&FileRef)) {
    KEPT.get().iter().for_each(|each| each(f));
}

type EachKept = fn(&mut dyn FnMut(&FileRef));
static KEPT: crate::cell::Bkl<alloc::vec::Vec<EachKept>> = crate::cell::Bkl::new(alloc::vec::Vec::new());

pub fn on_each_kept(f: EachKept) {
    KEPT.get().push(f);
}

pub fn register_release_deferred(f: fn(bool)) {
    RELEASE_DEFERRED.set(Some(f));
}

/// 大きなロックなしのソケットの read / write (syscall::fast: main.rs が register_fast_rw_sock で unix.rs の fast_rw を置く)
type FastRw = fn(&proc::Proc, u64, usize, usize, bool) -> Option<i64>;
static FAST_RW_SOCK: crate::cell::Early<Option<FastRw>> = crate::cell::Early::new(None);

pub fn register_fast_rw_sock(f: FastRw) {
    FAST_RW_SOCK.set(Some(f));
}

/// ファイルのロック (Linux の CONFIG_FILE_LOCKING: fs/locks.c)。main.rs が register_locks で locks.rs をつなぐ。つないで
/// いなければ、外すものはなにもせず、fcntl のロック (F_GETLK など) は EINVAL (Linux のないときと同じ。flock は locks.rs が
/// syscall::register で置くので ENOSYS)
pub trait FileLocks: Sync {
    /// 開いたものの最後の参照が閉じた: その flock と OFD ロックを外す
    fn release_file(&self, _file: &OpenFile) {}
    /// プロセス (ファイルの表 files) が f の fd を 1 つ閉じた: そのファイルの、そのプロセスの POSIX のロックをみな外す
    fn release_posix(&self, _files: usize, _f: &OpenFile) {}
    /// プロセスのファイルの表がなくなる: その POSIX のロックをみな外す
    fn release_owner(&self, _files: usize) {}
    /// fcntl の F_GETLK・F_SETLK・F_SETLKW と OFD のもの
    fn fcntl(&self, _f: &FileRef, _files: usize, _cmd: u64, _arg: usize) -> Result<i64, i64> {
        Err(-EINVAL)
    }
    /// F_SETLEASE / F_SETDELEG (fd はこわすときの知らせの si_fd)
    fn setlease(&self, _fd: i32, _f: &FileRef, _arg: i64, _deleg: bool) -> Result<i64, i64> {
        Err(-EINVAL)
    }
    /// F_GETLEASE / F_GETDELEG (なければ F_UNLCK)
    fn getlease(&self, _f: &FileRef, _deleg: bool) -> i64 {
        2
    }
    /// 開く・切りつめる前に、ぶつかるリースをこわす (Linux の break_lease。LEASES が 0 でないときだけ呼ぶ)。key は
    /// (ファイルシステム, inode)
    fn break_lease(&self, _key: (usize, u64), _write: bool, _nonblock: bool) -> Result<(), i64> {
        Ok(())
    }
    /// 名前や属性を変える前に、その inode (ディレクトリなら中を変える) の delegation (F_SETDELEG のもの) をこわし、
    /// 外すまで待つ (Linux の try_break_deleg と break_deleg_wait。LEASES が 0 でないときだけ呼ぶ)
    fn break_deleg(&self, _key: (usize, u64)) -> Result<(), i64> {
        Ok(())
    }
}

/// いま置いてあるリースの数 (locks.rs) と、Quiet を持つ人の数 (0 なら開くときにリースを見ない: ロックなしの open も使える)
pub static LEASES: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static QUIET: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// リースの数が n になった
pub fn set_leases(n: usize) {
    LEASES.store_mb(n + QUIET.load(core::sync::atomic::Ordering::Relaxed));
}

/// 持っているあいだ、大きなロックなしの open (fast_open、fastdir) に、新しく開かせない: 開いている口を数えてから、リースを置く、
/// ファイルシステムを外す・読むだけにするまで (Linux の generic_add_lease と do_dentry_open の smp_mb、mount_lock)。途中のものが fd を
/// 置くまで待つ: ext4 のロックの中で開くものは、ひとりで取って放せば出ている (fastdir の still が、取ってから数を見る)。棚から出すものは、
/// 棚のロックの中で数を見る (数える側は proc::each_open_file で同じロックを取る)
pub struct Quiet(());

impl Quiet {
    pub fn new() -> Quiet {
        QUIET.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        LEASES.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        drop(crate::smp::fs_lock());
        Quiet(())
    }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        QUIET.fetch_sub(1, core::sync::atomic::Ordering::SeqCst);
        LEASES.fetch_sub(1, core::sync::atomic::Ordering::SeqCst);
    }
}

/// ふつうの道でいま開いている (切りつめている) 途中のファイル ((ファイルシステム, inode), 書く口か)
static OPENING: crate::cell::Bkl<Vec<((usize, u64), bool)>> = crate::cell::Bkl::new(Vec::new());

/// 開いている途中のしるし (落とすと外れる)。リースをこわしてから fd に置くまでに、切りつめやディスクを待って大きなロックを
/// 放すことがある: そのあいだにリースを置かせない (Linux は break_lease の前に i_writecount と i_readcount を足す)
pub struct Opening((usize, u64), bool);

impl Opening {
    pub fn new(key: (usize, u64), write: bool) -> Opening {
        OPENING.get().push((key, write));
        Opening(key, write)
    }

    /// key を開いている途中の (読むだけの口の数, 書く口の数)
    pub fn counts(key: (usize, u64)) -> (usize, usize) {
        let w = |write: bool| OPENING.get().iter().filter(|o| **o == (key, write)).count();
        (w(false), w(true))
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        let v = OPENING.get();
        if let Some(i) = v.iter().position(|o| *o == (self.0, self.1)) {
            v.swap_remove(i);
        }
    }
}

struct NoLocks;

impl FileLocks for NoLocks {}

static LOCKS: crate::cell::Early<&'static dyn FileLocks> = crate::cell::Early::new(&NoLocks);

/// 起動のとき (main.rs) にファイルのロックをつなぐ
pub fn register_locks(l: &'static dyn FileLocks) {
    LOCKS.set(l);
}

pub fn locks() -> &'static dyn FileLocks {
    LOCKS.val()
}

/// poll のビット (Linux と同じ値)
pub const POLLIN: u32 = 0x1;
pub const POLLPRI: u32 = 0x2;
pub const POLLOUT: u32 = 0x4;
pub const POLLERR: u32 = 0x8;
pub const POLLHUP: u32 = 0x10;
pub const POLLRDNORM: u32 = 0x40;
pub const POLLWRNORM: u32 = 0x100;

/// 開いたものの中身の操作 (Linux の file_operations: Kind::Ops)。それぞれ、何も書かなければ名前のない inode
/// (anon_inode) のふるまい
pub trait FileOps: core::any::Any {
    /// /proc/PID/fd/N の readlink
    fn describe(&self) -> String;
    /// CLASSES の番号
    fn class(&self) -> usize {
        CLASSES.len() - 1
    }
    /// 待つかもしれないもの (読み書きは read と write で。O_NONBLOCK を見る)
    fn stream(&self) -> bool {
        false
    }
    /// 読み書き (ないものは EINVAL: Linux の f_op に read も read_iter もないもの。口が読めなければ、呼ぶ前に EBADF)
    fn read(&self, _dst: &mut [u8], _nonblock: bool) -> Result<usize, i64> {
        Err(crate::why::inval())
    }
    fn write(&self, _src: &[u8], _nonblock: bool) -> Result<usize, i64> {
        Err(crate::why::inval())
    }
    /// 読めるか、書けるか (Linux の FMODE_CAN_READ / FMODE_CAN_WRITE: f_op に read か read_iter、write か write_iter が
    /// あるもの)。ないものへの read、write、readv、writev は、入れ物を見る前に EINVAL
    fn can_rw(&self) -> (bool, bool) {
        (true, true)
    }
    /// readv / writev の形: Some(true) は Linux の read_iter / write_iter (入れ物みなで 1 回)、Some(false) は
    /// read / write だけ (do_loop_readv_writev: 入れ物ごとで、preadv2 / pwritev2 の flags は RWF_HIPRI のほかは
    /// EOPNOTSUPP)。None は入れ物ごとで、flags はふつうに見る
    fn rw_iter(&self, _write: bool) -> Option<bool> {
        None
    }
    fn stat(&self) -> Stat {
        Stat::dev(0o600, 0)
    }
    /// マウント (OpenFile::mount)
    fn mount(&self) -> (u64, bool) {
        (vfs::ANON_MNT, false)
    }
    /// /proc/PID/fdinfo/N に足すもの
    fn fdinfo(&self) -> Result<String, i64> {
        Ok(String::new())
    }
    /// 状態が変わるたびに増える数 (epoll の EPOLLET 用)
    fn event_gen(&self) -> u64 {
        0
    }
    /// 調べるための様子 (/proc/PID/stack の fd の一覧。desc は名前、rw は「r?w?h?」)。None なら「名前 r?w?h?」
    fn debug_state(&self, _desc: &str, _rw: &str) -> Option<String> {
        None
    }
    /// 読まれずに残っているもの (/proc/ai/fd)
    fn pending(&self) -> Option<u64> {
        None
    }
    /// FIONREAD (None なら端末の ioctl へ)
    fn fionread(&self) -> Option<Result<usize, i64>> {
        None
    }
    /// (読める, 書ける, 切れた)
    fn readiness(&self) -> (bool, bool, bool) {
        (true, true, false)
    }
    /// poll のビット (None なら readiness の 3 つで)
    fn poll_mask(&self) -> Option<u32> {
        None
    }
    /// poll_mask の答えを、poll、select か epoll_wait で人に渡した: 1 度だけ見せるものは、ここで消す
    fn poll_shown(&self) {}
    /// poll で待つときの印 (None はわからない)
    fn poll_keys(&self) -> Option<alloc::vec::Vec<usize>> {
        None
    }
    /// poll のビットか世代 (event_gen) が新しくなるとき、poll_keys の印が変わるときは、かならず (いまの) 印のどれかを poll_wake する。
    /// epoll はこれをあてにして、知らされたときだけ見る (試し用のカーネルは、見落としを MISSED と出す)
    fn poll_fixed(&self) -> bool {
        false
    }
    /// ロック (flock、fcntl) がかけられるか
    fn lockable(&self) -> bool {
        false
    }
    /// open で開いたもの (装置。F_GETFL に O_LARGEFILE を見せる)
    fn opened(&self) -> bool {
        false
    }
    /// 位置のあるもの (pread、pwrite、lseek、sendfile の位置: Linux の FMODE_LSEEK と FMODE_PREAD。待つことがなく、頼まれた
    /// 分を最後まで運ぶ): read_at、write_at、size で
    fn seekable(&self) -> bool {
        false
    }
    /// splice の位置と sync_file_range (Linux の FMODE_PREAD / FMODE_PWRITE のうち、ディスク)
    fn positional(&self) -> bool {
        false
    }
    /// RWF_NOWAIT で待たずに読み書きできる
    fn nowait(&self) -> bool {
        false
    }
    fn read_at(&self, _pos: usize, _dst: &mut [u8]) -> Result<usize, i64> {
        Err(-ESPIPE)
    }
    fn write_at(&self, _pos: usize, _src: &[u8]) -> Result<usize, i64> {
        Err(-ESPIPE)
    }
    /// 大きさ (lseek の SEEK_END。None は ESPIPE、seekable なら SEEK_SET と SEEK_CUR だけ)
    fn size(&self) -> Option<i64> {
        None
    }
    /// ブロック装置なら (読むだけか、論理ブロックの大きさ) (Linux の bdev_read_only と bdev_logical_block_size: fuseblk の
    /// マウントのもとに)
    fn bdev(&self) -> Option<(bool, u32)> {
        None
    }
    /// loop なら、もとのファイルのあるブロック装置の番号 (つないだものがブロック装置なら、それ)
    fn under(&self) -> Option<(u32, u32)> {
        None
    }
    /// ちぎれずに書ける口なら (unit_min, unit_max) (Linux の FMODE_CAN_ATOMIC_WRITE: ディスクが atomic write を
    /// うけつけ、そろって始まる区画のブロック装置。pwritev2 の RWF_ATOMIC と statx の STATX_WRITE_ATOMIC)
    fn atomic_unit(&self) -> Option<(u32, u32)> {
        None
    }
    /// ブロック装置の O_DIRECT のそろえ (メモリ、位置: statx の STATX_DIOALIGN。Linux の bdev_statx)
    fn dio_align(&self) -> Option<(u32, u32)> {
        None
    }
    /// ディスク (bdev が Some) の fsync と fdatasync (Linux の blkdev_fsync: 書きこみのキャッシュをディスクへ)
    fn fsync(&self) -> Result<(), i64> {
        Ok(())
    }
    /// RWF_ATOMIC で pos に書く (atomic_unit のあるものだけ)。入れ物は segs 個で、はじめは addr、みなで len バイト。
    /// たしかめてから fill で中身を写させる (さわれなければ EFAULT)
    #[allow(clippy::too_many_arguments)]
    fn write_atomic(&self, _pos: u64, _segs: usize, _addr: usize, _len: usize, _direct: bool, _nowait: bool, _fill: &mut dyn FnMut(&mut [u8]) -> Result<(), i64>) -> Result<usize, i64> {
        Err(-95)
    }
    /// lseek は何もせずいまの位置を返す (Linux の noop_llseek: inotify、fanotify、eventfd、signalfd、timerfd、epoll)
    fn noop_seek(&self) -> bool {
        false
    }
    /// lseek を自分で (/dev/kmsg: 位置はバイトでなく行)。None ならふつうのもの
    fn llseek(&self, _off: i64, _whence: u32) -> Option<Result<usize, i64>> {
        None
    }
    /// write は入れ物を見ない (/dev/full)
    fn blind_write(&self) -> bool {
        false
    }
    /// epoll に入れられるか (Linux の f_op->poll があるもの)
    fn pollable(&self) -> bool {
        true
    }
    /// ioctl (None ならふつうのもの: FIONREAD、端末 ...)。nonblock は O_NONBLOCK
    fn ioctl(&self, _req: u64, _arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        None
    }
    /// mmap (Linux の f_op->mmap: syscall.rs の mmap から。眠ってもよい)。画面 (/dev/fb0) はフレームバッファのページを
    /// そのまま、音の再生の口はリングバッファのページ、TCP のソケットはページのない写し (Linux の tcp_mmap: 書くもの、
    /// 実行するものは EPERM。さわると SIGBUS。Linux は getsockopt の TCP_ZEROCOPY_RECEIVE で受けたものをここに入れる)。
    /// 写せない種類は None (ENODEV)
    fn mmap(&self, _fr: &FileRef, _off: usize, _len: usize, _prot: u64) -> Option<Result<crate::vm::Backing, i64>> {
        None
    }
    /// MAP_SHARED でしか写せない (MAP_PRIVATE は EINVAL: Linux の perf_mmap の VM_SHARED)
    fn mmap_shared_only(&self) -> bool {
        false
    }
    /// 閉じた (最後の OpenFile が落ちた: Linux の f_op->release)
    fn release(&self) {}

    // ---- ソケットのもの (Linux の struct socket と proto_ops。ほかは何もしない) ----

    /// readiness を poll_mask から (読める: IN|HUP|ERR、書ける: OUT、切れた: HUP|ERR。recvmmsg のエラーも ERR に)
    fn mask_readiness(&self) -> bool {
        false
    }
    /// fd を閉じた (OpenFile がまだあっても: close のたびに)
    fn on_close(&self) {}
    /// poll / select が見ている (on) / やめた (大きなロックなしの read/write が起こしを頼むように)
    fn watch(&self, _on: bool) {}
    /// epoll に登録した
    fn mark_epolled(&self) {}
    /// いま中身があるか (パイプとソケット。ほかの流れはあるものとして)
    fn has_data(&self) -> bool {
        true
    }
    /// read で取りだした分だけを埋める (0 で埋めておかなくてよい)
    fn exact_read(&self) -> bool {
        false
    }
    /// 読み手のいない EPIPE の SIGPIPE は自分で (MSG_NOSIGNAL を見る)
    fn own_sigpipe(&self) -> bool {
        false
    }
    /// read と readv (入れ物みなで 1 回受ける: dgram の 1 つのメッセージ)
    fn readv(&self, _f: &FileRef, _iov: &[(usize, usize)], _nowait: bool) -> Option<Result<i64, i64>> {
        None
    }
    /// write と writev (入れ物みなを 1 回で送る)
    fn writev(&self, _f: &FileRef, _iov: &[(usize, usize)], _nowait: bool, _nosignal: bool) -> Option<Result<i64, i64>> {
        None
    }
    /// fchmod (sockfs の inode)
    fn chmod(&self, _mode: u32) -> Option<Result<i64, i64>> {
        None
    }
    /// 持ち主 (F_SETFL の O_NOATIME)
    fn owner(&self) -> Option<u32> {
        None
    }
    /// (持ち主, グループ, 許可) (sockfs の inode: fchown、utimensat)
    fn owner_mode(&self) -> Option<(u32, u32, u32)> {
        None
    }
    fn set_owner_mode(&self, _uid: Option<u32>, _gid: Option<u32>, _mode: u32) {}
    fn touch(&self, _mtime: Option<u64>) {}
    /// sockfs の inode の拡張属性: f に入れものとプロトコルの名前 (system.sockprotoname: Linux の sk_prot_creator の
    /// name) を渡す。持たないものは false
    fn sock_xattrs(&self, _f: &mut dyn FnMut(&mut crate::vfs::SockXattrs, &str)) -> bool {
        false
    }
    /// O_NONBLOCK が変わった (FIONBIO、F_SETFL)
    fn set_nonblock(&self, _on: bool) {}
    /// O_ASYNC の表の鍵 (fasync.rs: そのものの番地)。O_ASYNC を使えないもの (Linux の f_op->fasync がない) は None
    fn fasync_key(&self) -> Option<usize> {
        None
    }
    /// O_ASYNC の表にだれかいるかが変わった (ロックなしの道を使わないものの印に)
    fn fasync_changed(&self, _listed: bool) {}
    /// splice で位置のないものとして読む (TCP / UDP: Linux の tcp_splice_read と copy_splice_read)
    fn splice_stream(&self) -> bool {
        false
    }
    /// splice でパイプへ (Linux の sock_splice_read)
    fn splice_to_pipe(&self, _f: &FileRef, _pos: i64, _p: &Rc<PipeCell>, _len: usize, _nonblock: bool) -> Option<Result<usize, i64>> {
        None
    }
    /// splice でパイプから送る (Linux の splice_to_socket: SPLICE_F_MORE は MSG_MORE)。None なら write と同じ
    fn splice_from_pipe(&self, _src: &[u8], _nonblock: bool, _more: bool) -> Option<Result<usize, i64>> {
        None
    }
}

/// 装置のノードのあるマウント (FileOps::mount: /dev の下の path)
pub fn dev_mount(path: &str) -> (u64, bool) {
    vfs::mount_of(path.trim_start_matches('/'))
}

/// 文字デバイスの番号から開くもの (Linux の register_chrdev): (major, 開くもの)。開くものは minor と open の flags から
/// Kind (その minor がなければ None: ENXIO)。装置が起こすとき (modprobe) に置く
type ChrOpen = fn(u32, u32) -> Option<Result<Kind, i64>>;
static CHRDEVS: crate::spinlock::SpinLock<alloc::vec::Vec<(u32, ChrOpen)>> = crate::spinlock::SpinLock::new(alloc::vec::Vec::new());

pub fn register_chrdev(major: u32, open: ChrOpen) {
    let mut l = CHRDEVS.lock();
    l.retain(|(m, _)| *m != major);
    l.push((major, open));
}

/// ブロックデバイスの番号から開くもの (Linux の register_blkdev: block.rs と loop.rs が置く)。開くものは minor と open の
/// flags から (その minor がなければ None: ENXIO)
type BlkOpen = fn(u32, u32) -> Option<Result<Kind, i64>>;
static BLKDEVS: crate::spinlock::SpinLock<alloc::vec::Vec<(u32, BlkOpen)>> = crate::spinlock::SpinLock::new(alloc::vec::Vec::new());

pub fn register_blkdev(major: u32, open: BlkOpen) {
    let mut l = BLKDEVS.lock();
    l.retain(|(m, _)| *m != major);
    l.push((major, open));
}

/// ブロックデバイスのノード (major, minor) を開く
pub fn open_blkdev(major: u32, minor: u32, flags: u32) -> Result<Kind, i64> {
    const ENXIO: i64 = 6;
    let open = BLKDEVS.lock().iter().find(|(m, _)| *m == major).map(|&(_, f)| f);
    open.and_then(|f| f(minor, flags)).unwrap_or(Err(-ENXIO))
}

/// misc の装置 (major 10。Linux の misc_register): minor ごとに開くもの。register_chrdev(10, ..) より先に見る
type MiscOpen = fn(u32) -> Result<Kind, i64>;
static MISC: crate::spinlock::SpinLock<alloc::vec::Vec<(u32, MiscOpen)>> = crate::spinlock::SpinLock::new(alloc::vec::Vec::new());

pub fn register_misc(minor: u32, open: MiscOpen) {
    let mut l = MISC.lock();
    l.retain(|(m, _)| *m != minor);
    l.push((minor, open));
}

impl Kind {
    /// 位置のあるもの (ふつうのファイル、/dev/null と /dev/zero と乱数、ディスクと画面: pread、pwrite、lseek、sendfile の
    /// 位置。待つことがなく、頼まれた分を最後まで運ぶ)
    pub fn seekable(&self) -> bool {
        match self {
            Kind::Inode(..) | Kind::Null | Kind::Zero | Kind::Random => true,
            Kind::Ops(o) => o.seekable(),
            _ => false,
        }
    }

    /// splice の位置と sync_file_range のできるもの (ふつうのファイルとディスク)
    pub fn positional(&self) -> bool {
        match self {
            Kind::Inode(..) => true,
            Kind::Ops(o) => o.positional(),
            _ => false,
        }
    }

    /// 読めるか (write なら書けるか): Linux の FMODE_CAN_READ / FMODE_CAN_WRITE (FileOps::can_rw。pidfd と seccomp の
    /// listener は read も write もない)
    pub fn can_rw(&self, write: bool) -> bool {
        match self {
            Kind::Ops(o) => {
                let (r, w) = o.can_rw();
                if write { w } else { r }
            }
            Kind::PidFd(_) | Kind::SeccompNotify(_) => false,
            _ => true,
        }
    }

    /// readv / writev の形 (FileOps::rw_iter)
    pub fn rw_iter(&self, write: bool) -> Option<bool> {
        match self {
            Kind::Ops(o) => o.rw_iter(write),
            _ => None,
        }
    }

    /// Kind::Ops の中身が T なら、それを借りて (Rc を写さない: 大きなロックなしの道からも)
    // [lockless]
    pub fn ops_ref<T: FileOps>(&self) -> Option<&T> {
        match self {
            Kind::Ops(o) => (&**o as &dyn core::any::Any).downcast_ref::<T>(),
            _ => None,
        }
    }

    /// Kind::Ops の中身が T なら、その Rc (それぞれが fd から自分のものを取りだす: Linux の file->private_data)
    pub fn ops<T: FileOps>(&self) -> Option<Rc<T>> {
        match self {
            Kind::Ops(o) => (o.clone() as Rc<dyn core::any::Any>).downcast::<T>().ok(),
            _ => None,
        }
    }
}

/// /dev/full: 読めば 0、書けば (0 バイトでも、入れ物を見ずに) ENOSPC
struct Full;

impl FileOps for Full {
    fn describe(&self) -> String {
        "/dev/full".into()
    }
    fn class(&self) -> usize {
        7
    }
    fn stat(&self) -> Stat {
        Stat::dev(vfs::S_IFCHR | 0o666, (1 << 8) | 7)
    }
    fn opened(&self) -> bool {
        true
    }
    fn seekable(&self) -> bool {
        true
    }
    fn noop_seek(&self) -> bool {
        true
    }
    fn nowait(&self) -> bool {
        true
    }
    fn pollable(&self) -> bool {
        false
    }
    fn blind_write(&self) -> bool {
        true
    }
    fn read_at(&self, _pos: usize, dst: &mut [u8]) -> Result<usize, i64> {
        dst.fill(0);
        Ok(dst.len())
    }
    fn write_at(&self, _pos: usize, _src: &[u8]) -> Result<usize, i64> {
        Err(-28) // ENOSPC
    }
}

/// 開いたものの種類の名前 (Kind::class の番号。/proc/bkl が fd のシステムコールを分ける)
pub const CLASSES: [&str; 10] = ["file", "proc", "pipe", "unix", "inet", "eventfd", "tty", "dev", "timerfd", "other"];

/// いまのプロセスの fd の開いたものの種類 (CLASSES の番号。大きなロックを持って。fd がなければ other)
pub fn class_of(fd: u64) -> usize {
    let other = CLASSES.len() - 1;
    let Some(files) = proc::current().files.as_ref() else { return other };
    files.get().get(fd).and_then(|f| f.try_borrow().ok().map(|o| o.kind.class())).unwrap_or(other)
}

impl Kind {
    /// CLASSES の番号
    pub fn class(&self) -> usize {
        match self {
            Kind::Inode(_, p) => {
                // (覚えている名前で足りる: 数えるだけ)
                let p = p.text().trim_start_matches('/');
                let top = p.split('/').next().unwrap_or("");
                if top == "proc" || top == "sys" { 1 } else { 0 }
            }
            Kind::PipeRead(_) | Kind::PipeWrite(_) | Kind::PipeRw(_) => 2,
            Kind::Tty(_) | Kind::PtyMaster(_) => 6,
            Kind::Null | Kind::Zero | Kind::Random => 7,
            Kind::PidFd(_) | Kind::Landlock(_) | Kind::SeccompNotify(_) => 9,
            Kind::Ops(o) => o.class(),
        }
    }

    /// デバイスファイルを開いたときの中身
    pub fn of_dev(major: u32, minor: u32, flags: u32) -> Result<Kind, i64> {
        const ENXIO: i64 = 6;
        let tty = match (major, minor) {
            (1, 3) => return Ok(Kind::Null),
            (1, 5) => return Ok(Kind::Zero),
            (1, 7) => return Ok(Kind::Ops(Rc::new(Full))),
            (1, 8) | (1, 9) => return Ok(Kind::Random),
            (5, 0) => {
                let t = tty::controlling().ok_or(-ENXIO)?;
                tty::ref_slave(&t);
                t
            }
            // /dev/console と /dev/ttyAMA0 はどちらもコンソールの UART
            (5, 1) | (204, 64) => tty::console(),
            (5, 2) => return Ok(Kind::PtyMaster(tty::open_ptmx()?)),
            (136, n) => tty::open_host_slave(n as usize)?,
            // 装置 (画面、キーボードやマウス、音 ...: register_chrdev で置いたもの)
            _ => {
                if major == 10
                    && let Some(open) = MISC.lock().iter().find(|(m, _)| *m == minor).map(|&(_, f)| f)
                {
                    return open(flags);
                }
                let open = CHRDEVS.lock().iter().find(|(m, _)| *m == major).map(|&(_, f)| f);
                return open.and_then(|f| f(minor, flags)).unwrap_or(Err(-ENXIO));
            }
        };
        if flags & O_NOCTTY == 0 {
            tty::maybe_acquire(&tty);
        }
        Ok(Kind::Tty(tty))
    }
}

pub struct OpenFile {
    pub kind: Kind,
    pub offset: usize,
    pub flags: u32,
    /// ディレクトリ: getdents で読んだ一覧 (位置から読めないもの (vfs の readdir_offsets と readdir_hashed) だけ。位置は何番めか)。はじめ
    /// の getdents (位置 0) で読んだものを使い続ける: 読みながら消しても番号がずれず、読み飛ばさない。rewinddir で 0 に戻れば読みなおす
    dirents: Option<Rc<Vec<vfs::DirEntry>>>,
    /// ふつうのファイルを読んでいる途中 (read_inode_file。ディスクを眠って待つことがある)。同じ開いたファイルを
    /// 読むほかの人は、終わるまで待つ (オフセットを同時に進めない)
    reading: bool, // 位置を使っている途中 (pos_hold)
    /// 閉じたら棚 (Shelf) にしまってよい: ext4 のふつうのファイルを、読むだけの口で、ほかの印なしに開いたもの
    /// (sysfile::open_found がつける)
    pub reuse: u32,
    /// flock か OFD ロックを置いたことがある (閉じるときに外す): 棚にはしまわない
    pub locked: bool,
    /// LSM (landlock) が開いたときに覚えたもの: 許されなかった TRUNCATE と IOCTL_DEV (デバイスだけ)。あとの ftruncate と
    /// ioctl はこれで決める (security::file_truncate と file_ioctl。Linux の landlock_file の allowed_access。渡された fd
    /// でも、層のないプロセスでも同じ)。0 でなければ棚にしまわない
    pub lsm_deny: u32,
    /// ソケット: recvmmsg が 1 つ目より後でしくじったときのエラー (負の errno、0 はなし)。次の受けとり (recv、recvmsg、
    /// recvmmsg、read) か SO_ERROR で返して消す。aios がえらんだちがい (recvmmsg-error): Linux はソケットの sk_err に書く
    /// ので、次の send や ICMP のエラーや SO_ERROR が持っていき、受けとる側に返らないことがある (recvmmsg(2) の BUGS)
    pub recv_err: i64,
    /// ソケット: sendmmsg が 1 つ目より後でしくじったときのエラー (負の errno、0 はなし)。次の送り (send、sendto、
    /// sendmsg、sendmmsg、write) か SO_ERROR で返して消し、それまで POLLERR。aios がえらんだちがい (sendmmsg-error):
    /// Linux はなくす (sendmmsg(2) の BUGS: 次の送りはふつうに送れ、SO_ERROR も 0)
    pub send_err: i64,
    /// 開いた (作った) プロセスの LSM のラベル (なければ None: Linux の file->f_security、AppArmor の aa_file_ctx の
    /// label)。ソケットをほかのラベルのプロセスが読み書きするときに見なおす (security::file_permission)
    pub label: Option<crate::security::Label>,
    /// 持ち主 (F_SETOWN、F_SETSIG: fasync.rs。はじめて要るときに作る。Linux の file->f_owner)
    pub fown: Option<Rc<crate::fasync::Fown>>,
    /// この open が作ったファイル (F_CREATED_QUERY。Linux の FMODE_CREATED)
    pub created: bool,
    /// 知らせのあるファイル (Inode::poll_event) で、この口が最後に読んだときの数 (開いたばかりは 0: Linux の kernfs の
    /// of->event)。ちがえば poll は POLLPRI | POLLERR も
    pub seen_event: u64,
    /// 名前つきのパイプ (FIFO) を開いたもの: そのファイルシステムの inode と開いたパス (Linux の FIFO の file の
    /// f_inode と f_path。中身のパイプは kind で、fstat や fchmod、xattr、/proc/PID/fd、inotify はこの inode と
    /// パス: node)
    pub fifo: Option<(InodeRef, Spot)>,
    /// この口の読み書きと閉じるのは知らせない (inotify にも fanotify にも: Linux の FMODE_NONOTIFY)。fanotify が渡す fd
    /// (見張る人が読んでも、できごとが続かないように) と O_PATH のもの
    pub nonotify: bool,
    /// 開いたときに、許しを待てる fanotify のグループの印がなかった: 読む許し (FAN_ACCESS_PERM) を聞かない (Linux の
    /// FMODE_NONOTIFY_PERM)
    pub noperm: bool,
    /// 開いたときに、このファイルの中身の前の許し (FAN_PRE_ACCESS) を待つ印があった: 読む・書く・写す前に聞く (Linux の
    /// FMODE_FSNOTIFY_HSM。あとで置かれた印は、開きなおすまで聞かない)
    pub hsm: bool,
    /// 先読みの知らせ (posix_fadvise の POSIX_FADV_NORMAL 0、RANDOM 1、SEQUENTIAL 2: Linux の FMODE_RANDOM と f_ra)
    pub advice: u8,
    /// 読んでいる途中の、文字で作った中身 (Inode::text) と、次に読む位置
    text: Text,
    /// 開くたびにちがう番号 (fast_getdents: 門の外で読んでいるあいだに閉じて、同じ場所に別のものが開かれていないか)
    serial: u64,
}

/// OpenFile の serial
static SERIAL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// 文字で作った中身の、いま持っている分 (Linux の seq_file の buf と read_pos)
struct Made {
    s: String,
    /// s のはじめの位置と、次に読む位置
    base: usize,
    next: usize,
    /// 作ったばかりで、まだ読んでいない
    fresh: bool,
    /// つづきを作るところ (Inode::text_part の at)。None なら s が終わりまで
    more: Option<usize>,
}
type Text = Option<alloc::boxed::Box<Made>>;

/// 文字で作るファイル (Inode::text_part) の off から want バイト (か、終わりまで) を text に。前の読みのつづきなら、そのとき作った
/// ものを使う: 読むたびに作ると、大きいもの (たくさん写しているプロセスの maps や smaps) は、読む回数だけ時間がかかる。ほかの位置
/// なら、はじめから作りなおす。文字で作るものでなければ None。作るあいだ眠ることがある
fn fill(text: &mut Text, ino: &InodeRef, off: usize, want: usize) -> Option<Result<(), i64>> {
    if text.as_ref().is_none_or(|t| t.next != off || off == 0 && !t.fresh) {
        *text = match ino.text_part(0)? {
            Ok((s, more)) => Some(alloc::boxed::Box::new(Made { s, base: 0, next: off, fresh: true, more })),
            Err(e) => return Some(Err(e)),
        };
    }
    let t = text.as_mut()?;
    while let Some(at) = t.more
        && t.base + t.s.len() < off.saturating_add(want)
    {
        // もう読んだ分は捨てる
        let read = off.saturating_sub(t.base).min(t.s.len());
        t.s.drain(..read);
        t.base += read;
        match ino.text_part(at)?.and_then(|(s, more)| crate::heap::line(&mut t.s, format_args!("{}", s)).map(|()| more)) {
            Ok(more) => t.more = more,
            // とちゅうで読めなくなった (プロセスが片づいた): あるところまで
            Err(_) if t.base + t.s.len() > off => t.more = None,
            Err(e) => return Some(Err(e)),
        }
    }
    Some(Ok(()))
}

/// 文字で作るファイルの off から読む。終わり (0) まで読んだら捨てる。文字で作るものでなければ None
fn read_text(text: &mut Text, ino: &InodeRef, off: usize, dst: &mut [u8]) -> Option<Result<usize, i64>> {
    if let Err(e) = fill(text, ino, off, dst.len())? {
        return Some(Err(e));
    }
    let t = text.as_mut()?;
    let rest = off.checked_sub(t.base).and_then(|at| t.s.as_bytes().get(at..)).unwrap_or(&[]);
    let n = rest.len().min(dst.len());
    dst[..n].copy_from_slice(&rest[..n]);
    (t.next, t.fresh) = (off + n, false);
    if n == 0 && !dst.is_empty() {
        *text = None;
    }
    Some(Ok(n))
}

/// pread から: 開いた口の、文字で作った中身を使って読む (作るあいだは口を借りない: 中身が自分の口を見ることがある)
pub fn pread_inode(f: &FileRef, ino: &InodeRef, off: usize, dst: &mut [u8]) -> Result<usize, i64> {
    let mut text = f.borrow_mut().text.take();
    let r = read_text(&mut text, ino, off, dst);
    f.borrow_mut().text = text;
    r.unwrap_or_else(|| ino.read_at(off, dst))
}

pub type FileRef = Rc<RefCell<OpenFile>>;

/// pidfd の印 (Linux の PIDFD_THREAD = O_EXCL): そのスレッドを指す pidfd (open のときだけの印なので、ほかのファイルには残らない)
pub const PIDFD_THREAD: u32 = 0o200;
/// pidfd の印 (Linux の PIDFD_AUTOKILL = O_TRUNC): 最後に閉じると、そのプロセスを SIGKILL (clone3 の CLONE_PIDFD_AUTOKILL だけ)
pub const PIDFD_AUTOKILL: u32 = 0o1000;

/// 開いたものの数 (Linux の nr_files)。CPU ごとに数えて、BATCH こたまるたびに合計 (OPENED) へ: 開く・閉じるのたびに、みなで同じ行を
/// とりあわないように
#[repr(align(64))]
struct Near(core::sync::atomic::AtomicIsize);
static NEAR: [Near; crate::smp::MAXCPU] = [const { Near(core::sync::atomic::AtomicIsize::new(0)) }; crate::smp::MAXCPU];
static OPENED: core::sync::atomic::AtomicIsize = core::sync::atomic::AtomicIsize::new(0);
const BATCH: isize = 32;
/// 開いたものの数の上限 (Linux の fs.file-max)。0 なら、はじめの値 (file_max)
pub static FILE_MAX: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

fn tally(n: isize) {
    use core::sync::atomic::Ordering::Relaxed;
    let near = &NEAR[crate::smp::id()].0;
    if (near.fetch_add(n, Relaxed) + n).abs() >= BATCH {
        OPENED.fetch_add(near.swap(0, Relaxed), Relaxed);
    }
}

/// いま開いているものの数
pub fn opened() -> usize {
    use core::sync::atomic::Ordering::Relaxed;
    (OPENED.load(Relaxed) + NEAR.iter().map(|n| n.0.load(Relaxed)).sum::<isize>()).max(0) as usize
}

/// 上限 (はじめは Linux の files_maxfiles_init と同じく RAM の 10 KiB に 1 つ)
pub fn file_max() -> usize {
    match FILE_MAX.load(core::sync::atomic::Ordering::Relaxed) {
        0 => (crate::memlayout::ram_size() / 10240).max(8192),
        n => n,
    }
}

/// 数えなくても、上限まで間があるとわかる
pub fn roomy() -> bool {
    let most = OPENED.load(core::sync::atomic::Ordering::Relaxed) + BATCH * crate::smp::MAXCPU as isize;
    most <= isize::try_from(file_max()).unwrap_or(isize::MAX)
}

/// あと more こ開いてよいか (Linux の alloc_empty_file: 上限に着いていたら、CAP_SYS_ADMIN のほかは ENFILE)
pub fn room(more: usize) -> Result<(), i64> {
    const ENFILE: i64 = 23;
    if roomy() || opened() + more <= file_max() || crate::cred::current().capable_noaudit(crate::cred::CAP_SYS_ADMIN) {
        return Ok(());
    }
    // いちばん多かったときをこえたら、1 行 (Linux と同じ)
    static MOST: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
    let n = opened();
    if n > MOST.fetch_max(n, core::sync::atomic::Ordering::Relaxed) {
        crate::println!("VFS: file-max limit {} reached", file_max());
    }
    Err(-ENFILE)
}

pub fn new(mut kind: Kind, flags: u32) -> FileRef {
    tally(1);
    let mut hsm = false;
    if let Kind::Inode(ino, path) = &mut kind {
        // bind していない nsfs の口は、どのマウントの namespace のものでもない
        if crate::ns::bare(ino, path.text()).is_some() {
            *path = Spot::nowhere(String::from(path.text()));
        }
        path.mine(ino.id());
        ino.opened();
        vfs::notify::node_opened(ino);
        hsm = flags & O_PATH == 0 && crate::vfs::notify::pre_watched(path, ino);
    }
    Rc::new(RefCell::new(OpenFile {
        kind,
        offset: 0,
        flags,
        dirents: None,
        reading: false,
        reuse: 0,
        locked: false,
        lsm_deny: 0,
        recv_err: 0,
        send_err: 0,
        label: crate::cred::current().label.clone(),
        fown: None,
        created: false,
        seen_event: 0,
        fifo: None,
        nonotify: flags & O_PATH != 0,
        noperm: crate::vfs::notify::PERM_WATCHED.load(core::sync::atomic::Ordering::Relaxed) == 0,
        hsm,
        advice: 0,
        text: None,
        serial: SERIAL.fetch_add(1, core::sync::atomic::Ordering::Relaxed),
    }))
}

/// 閉じたふつうのファイルの棚 (fd の表ごと)。aios のしかけ (Linux にはない): 読むだけで開いた ext4 のふつうのファイルを
/// 閉じるとき、ほかにだれも持っていず (dup も fork もしていない)、ロックも IN_OPEN / IN_CLOSE の見張りもなければ、
/// OpenFile を捨てずにここへしまう (大きなロックなしの close: fast_close)。同じパスを同じ口でまた開くとき、statc の表が、
/// そのパスはいまも同じ inode をさし、呼んだ人が読めると答えれば、棚から出していちばん小さい空いた fd に置く
/// (大きなロックなしの open: fast_open)。どちらも Rc の参照の数は変えない (動かすだけ)。棚のものを捨てるのは大きなロックの
/// 中だけ: ファイルを消して inode のリンクが 0 になったとき (extfs の unlink_node: 消したファイルの場所がすぐ返るように)、
/// umount、IN_OPEN / IN_CLOSE の見張りを置くとき、exec と exit (表といっしょに)。マウントが変わったあとのものは
/// (statc の版がちがう) 使わない
/// 2 つめは、大きなロックなしの open がとっておいた fd の番号 (+1。0 は空き。棚のロックの中で変える: Slot)
pub struct Shelf(crate::spinlock::SpinLock<Vec<Shelved>>, [core::sync::atomic::AtomicUsize; RESERVE_MAX]);

/// 1 つの表で同時にとっておける fd の数 (ほかのスレッドの大きなロックなしの open が開いている途中のもの。こえればふつうの道へ)。
/// 途中のものは CPU の数まで (大きなロックなしの道は眠らない)
const RESERVE_MAX: usize = 32;

impl Default for Shelf {
    fn default() -> Self {
        Self(crate::spinlock::SpinLock::new(Vec::new()), [const { core::sync::atomic::AtomicUsize::new(0) }; RESERVE_MAX])
    }
}

impl Shelf {
    /// fd がほかのスレッドの大きなロックなしの open にとっておかれている (Linux の、alloc_fd したが fd_install していない
    /// もの)。ふつうの道 (proc::Files の add、put_at) は門の中で見る: add はとばし、dup2 などは EBUSY
    pub fn reserved(&self, fd: usize) -> bool {
        self.1.iter().any(|r| r.load(core::sync::atomic::Ordering::Relaxed) == fd + 1)
    }
}

/// 大きなロックなしの open がとっておいた fd (reserve。Linux の alloc_fd)。置くのは place (fd_install)。置かずに落とせば返す。
/// とっておくのと置くのは、それぞれ門の中で (ほかのスレッドと表を分けているとき)。あいだ (ext4 で引いて開く) は門の外:
/// ほかのスレッドの close や dup2 (ふつうの道) を待たせない。とっておいた fd には、ふつうの道は置かない
pub struct Slot {
    files: *const proc::Shared<proc::Files>,
    k: usize,
    pub fd: usize,
}

impl Drop for Slot {
    // [lockless]
    fn drop(&mut self) {
        let t = unsafe { (*self.files).get() };
        let _l = t.shelf.0.lock();
        t.shelf.1[self.k].store(0, core::sync::atomic::Ordering::Relaxed);
    }
}

/// いちばん小さい空いた fd (nofile まで。表を伸ばすのはふつうの道で) をとっておく
pub fn reserve(files: &proc::Shared<proc::Files>) -> Option<Slot> {
    use core::sync::atomic::Ordering::Relaxed;
    let t = files.get();
    let _g = if files.private() { None } else { Some(t.gate.read()?) };
    let _l = t.shelf.0.lock();
    let k = t.shelf.1.iter().position(|r| r.load(Relaxed) == 0)?;
    let fd = t.free_fd(0, t.fds.len().min(t.nofile))?;
    t.shelf.1[k].store(fd + 1, Relaxed);
    Some(Slot { files, k, fd })
}

/// とっておいた fd に置く (棚のロックの中で: 呼ぶ人が門と棚のロックを持っている)。fd を返す
fn place_locked(fds: &mut [Option<proc::Fd>], shelf: &Shelf, slot: Slot, file: FileRef, cloexec: bool) -> usize {
    let fd = slot.fd;
    fds[fd] = Some(proc::Fd { file, cloexec });
    shelf.1[slot.k].store(0, core::sync::atomic::Ordering::Relaxed);
    core::mem::forget(slot);
    fd
}

/// 開いたものの覚えている名前が古ければ r.0 を true に。apply なら直す (membarrier::stopped の中で)。使っている途中 (借りている) で
/// 直せなければ、r.1 を false に
pub fn settle(f: &FileRef, apply: bool, r: &mut (bool, bool)) {
    // だれが借りていても、読むのはよい (名前を変えるのは、ここだけ)
    if !unsafe { &*f.as_ptr() }.node().is_some_and(|(_, s)| s.stale()) {
        return;
    }
    r.0 = true;
    if !apply {
        return;
    }
    let Ok(mut of) = f.try_borrow_mut() else { return r.1 = false };
    let of = &mut *of;
    if let (Kind::Inode(_, s), _) | (_, Some((_, s))) = (&mut of.kind, &mut of.fifo) {
        s.settle();
    }
}

/// 開いているディレクトリ f からたどる前に: 名前が変わっていれば、覚えも直す (つぎからは、大きなロックなしの道でも引ける)
pub fn refresh(f: &FileRef) {
    let mut r = (false, true);
    settle(f, false, &mut r);
    if r.0 {
        crate::membarrier::stopped(|| settle(f, true, &mut r));
    }
}

/// 門に入る (ほかのスレッドと表を分けているとき)。表を変えている人 (大きなロックの中の close、dup2 など。すぐ終わる) が
/// いれば、終わるのを待つ (とっておいた fd に置くのは、やめられない)。ext4 のロックを持って呼んではいけない (proc::Gate)
pub fn gate_wait(files: &proc::Shared<proc::Files>) -> Option<crate::proc::GateRead<'_>> {
    if files.private() {
        return None;
    }
    let mut w = crate::lastwords::Wait::new();
    loop {
        if let Some(g) = files.get().gate.read() {
            return Some(g);
        }
        w.spin();
    }
}

/// 大きなロックなしの open (fastdir::fast_open) が新しく開いたファイルを、とっておいた fd に置く。fd を返す。呼ぶ人は、
/// この表の門 (gate_wait) の中にいる
pub fn place(slot: Slot, file: FileRef, cloexec: bool) -> usize {
    let files = unsafe { &*slot.files };
    let t = files.get();
    let _l = t.shelf.0.lock();
    place_locked(&mut t.fds, &t.shelf, slot, file, cloexec)
}

struct Shelved {
    file: FileRef,
    /// しまったときの statc の全体の版
    epoch: u64,
}

impl Shelf {
    /// 棚のロック (ほかのプロセスの表を読むとき: proc::Files::get_other)
    pub fn hold(&self) -> impl Sized + '_ {
        self.0.lock()
    }
}

/// fork や exec で表を写すとき、棚は空から (しまったものは、その表のもの)
impl Clone for Shelf {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// 表が落ちる (exit、exec で前の表を手放す): しまってあったものもいっしょに落ちる
impl Drop for Shelf {
    fn drop(&mut self) {
        self.0.lock().iter().for_each(|s| unshelve(unsafe { &*s.file.as_ptr() }));
    }
}

/// 1 つの表の棚にしまう数の上限
const SHELF_MAX: usize = 8;

/// 棚にあるものの数 (みなの表の。0 なら捨てるときに表をなめない)
static SHELVED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// 消したファイルを棚に残さないためのもの。inode の id のハッシュで箱に分ける
struct IdBox {
    /// 棚にあるものの数 (しまう途中のものも)
    shelved: core::sync::atomic::AtomicU32,
    /// リンクが 0 になるたびに 2 ふえる版。開いたとき (OpenFile::reuse) とちがえば、閉じても棚にしまわない: 前は、消すたびに
    /// みなのプロセスの fd を見て印を落としていた (20000 こ開いている人がいると、消すたびに 0.35 ms)
    gone: core::sync::atomic::AtomicU32,
}

static ID_BOXES: [IdBox; 1024] = [const { IdBox { shelved: core::sync::atomic::AtomicU32::new(0), gone: core::sync::atomic::AtomicU32::new(0) } }; 1024];

// [lockless]
fn id_box(id: (usize, u64)) -> &'static IdBox {
    &ID_BOXES[((id.1 ^ (id.0 as u64).rotate_left(32)).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54) as usize]
}

/// 閉じたら棚にしまってよい印をつける (sysfile の open_found は大きなロックの中で、fastdir::fast_open は ext4 のロックの中で)
pub fn reuse_on(f: &FileRef) {
    let mut b = f.borrow_mut();
    if let Kind::Inode(ino, _) = &b.kind {
        let v = id_box(ino.id()).gone.load(core::sync::atomic::Ordering::Relaxed) | 1;
        b.reuse = v;
    }
}

/// 棚のロックの中で: 棚にしまう数に入れる。開いてからリンクが 0 になった (かもしれない) ものは false (しまわない)。数を足してから
/// 版を見る: 消す側 (shelf_forget) は、版を進めてから数を見る
// [lockless]
fn shelve(of: &OpenFile) -> bool {
    use core::sync::atomic::Ordering::SeqCst;
    let Kind::Inode(ino, _) = &of.kind else { return false };
    let b = id_box(ino.id());
    SHELVED.fetch_add(1, SeqCst);
    b.shelved.fetch_add(1, SeqCst);
    let ok = b.gone.load(SeqCst) | 1 == of.reuse;
    if !ok {
        unshelve(of);
    }
    ok
}

/// 棚から出したものを数から引く
// [lockless]
fn unshelve(of: &OpenFile) {
    use core::sync::atomic::Ordering::SeqCst;
    if let Kind::Inode(ino, _) = &of.kind {
        id_box(ino.id()).shelved.fetch_sub(1, SeqCst);
        SHELVED.fetch_sub(1, SeqCst);
    }
}

/// IN_OPEN か IN_CLOSE を待つ見張りの数 (大きなロックなしの open / close はできごとを出さないので、0 でなければふつうの道で。
/// inotify.rs の count)
pub static OPEN_WATCHED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// 大きなロックなしの書きたし (fast_write_file と ExtFs::fast_append) の数: [0] 書いた、ふつうの道へ: [1] ファイルの形
/// (大きさの終わりでない、ふつうのファイルでない、フラグ、inode がキャッシュにない)、[2] 書き出すころ、[3] 最後の extent の
/// つづきにならない・ブロックがキャッシュにない (append_fits)、[4] 見張りか copy-append のあいだ、ほか。/proc/bkl に出す
pub static FAST_WRITE: crate::cell::Tally<5> = crate::cell::Tally::new();

/// 大きなロックの中で O_APPEND の終わりを読んでから書くもの (splice.rs の copy-append) の数。0 でなければ大きなロックなしの
/// 書きたし (Inode::fast_append) はふつうの道へ (読んだ終わりのあとに書きたされると、その上に書いてしまう)
pub static SLOW_APPENDS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// SLOW_APPENDS を持つしるし (落とすと引く)。足してから ext4 のロックをひとりで取って放し、いま書きたしているものが
/// 出るのを待つ (書きたしは ext4 のロックをいっしょに持ってから数を見る)。O_APPEND の終わりを読む前に
pub struct SlowAppend(());

impl SlowAppend {
    pub fn new() -> SlowAppend {
        SLOW_APPENDS.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        drop(crate::smp::fs_lock());
        SlowAppend(())
    }
}

impl Drop for SlowAppend {
    fn drop(&mut self) {
        SLOW_APPENDS.fetch_sub(1, core::sync::atomic::Ordering::SeqCst);
    }
}

/// IN_MODIFY を待つ見張りの数 (大きなロックなしの書きたし fast_write_file は、0 でなければふつうの道へ: できごとを出す。
/// inotify.rs の count)
pub static MODIFY_WATCHED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// 大きなロックなしの open / close の数: [0] 棚から開いた、[1] ない (ENOENT) と答えた、[2] 棚にしまった、
/// ふつうの道へ: [3] statc の表にない・古い、[4] 棚になく、新しくも開けない、[5] 開けない形 (フラグ、fd の表、見張り)、
/// [6] しまえない (分けている、ロック、棚がいっぱい)。[7] 棚になく、ext4 の名前と inode から新しく開いた。/proc/bkl に出す
pub static FAST_OPEN: crate::cell::Tally<8> = crate::cell::Tally::new();

// [lockless]
fn note(i: usize) {
    FAST_OPEN.count(i);
}

/// 大きなロックなしの openat (syscall::fast): O_RDONLY か O_WRONLY か O_RDWR (と O_CLOEXEC / O_LARGEFILE / O_NOCTTY)
/// だけで (O_NOFOLLOW は「ない」の答えだけ: git は .gitignore をディレクトリごとに O_NOFOLLOW で開く)、絶対のパスか、いまのディレクトリか開いているディレクトリ (statc の dir_base) からのもの。statc の表が
/// 「ない」と答えれば ENOENT (ふつうの道と同じわけを /proc/ai/why に)、ふつうのファイルで呼んだ人が読めて (書けて)、
/// 読むだけの口で、同じパスと inode と口のものが棚にあれば、それを置く。棚になく (書く口はいつも)、リンクをたどらずに
/// 着くものなら、ext4 の名前と inode から新しく開く (fastdir::fast_open)。ほかは None (ふつうの道へ)
pub fn fast_open(me: &proc::Proc, dirfd: i64, pathp: usize, flags: u64) -> Option<i64> {
    use core::sync::atomic::Ordering::Relaxed;
    // リースがあれば、こわすのはふつうの道で
    if LEASES.load(Relaxed) != 0 {
        return None;
    }
    const O_LARGEFILE: u64 = abi::O_LARGEFILE as u64;
    const O_CLOEXEC: u64 = 0o2000000;
    const OPENAT: u64 = crate::syscall::nr::OPENAT;
    const O_DIRECTORY: u64 = abi::O_DIRECTORY as u64;
    const O_NOFOLLOW: u64 = abi::O_NOFOLLOW as u64;
    let acc = flags & O_ACCMODE as u64;
    let nofollow = flags & O_NOFOLLOW != 0;
    // O_DIRECTORY (opendir) は読むだけの口で、ディレクトリなら (ほかはふつうの道が EISDIR や ENOTDIR を)
    let dir = flags & O_DIRECTORY != 0;
    if flags & !(O_ACCMODE as u64 | O_LARGEFILE | O_CLOEXEC | O_NOCTTY as u64 | O_DIRECTORY | O_NOFOLLOW) != 0 || acc == O_ACCMODE as u64 || (dir && acc != O_RDONLY as u64) || me.has_cred_work(proc::CRED_SANDBOX) || OPEN_WATCHED.load(Relaxed) != 0 {
        note(5);
        return None;
    }
    // fd の表はほかのスレッドと分けていてもよい: 表と cwd を見るところ (statc と、fd をとっておく・置くところ) は門の中で
    let files = me.files.as_ref()?;
    let mut norm = [0u8; crate::statc::PATH];
    let (epoch, ver) = (crate::statc::epoch(), vfs::mounts_ver());
    let Some((ans, len)) = crate::statc::open_lookup(me, dirfd, pathp, !nofollow, &mut norm) else {
        note(3);
        return None;
    };
    let (st, plain, fresh, base, mnt) = match ans {
        crate::statc::Open::Missing(looked) => {
            note(1);
            return Some(crate::statc::missing(me, OPENAT, &norm[..len], looked));
        }
        // O_NOFOLLOW であるもの (リンクなら ELOOP、ほかは開いた口の flags に残す) は、ふつうの道で
        crate::statc::Open::Found(..) if nofollow => {
            note(5);
            return None;
        }
        crate::statc::Open::Found(st, plain, fresh, base, mnt) => (st, plain, fresh, base, mnt),
    };
    // 読むだけの口で表の stat が古い (inode を書いたあと) なら、stat と同じく、いまの inode のものに書きなおす
    // (statc::open_now)。書きなおさないと、新しく開く道がいつもうまくいって、だれも覚えなおさず、棚を見ない
    // (同じファイルを開きなおすたびに新しく開き、閉じたものは棚をふさいでいた)
    let (st, fresh) = if fresh || acc != O_RDONLY as u64 {
        (st, fresh)
    } else {
        match crate::statc::open_now(me, &norm[..len], st, base) {
            Some(now) => (now, true),
            None => (st, false),
        }
    };
    // ここからふつうの道へ渡すものは、表の答えをいま確かめたもの (ふつうの道は覚えなおさない)
    let pass = |i: usize| {
        note(i);
        crate::statc::seen_set(me.pid, pathp);
        None
    };
    // 読めなければ (書けなければ)、ふつうの道が EACCES とそのわけを (stat が古ければ、新しく開く道が ext4 の中でも)
    let m = vfs::Meta { mode: st.mode, uid: st.uid, gid: st.gid, ..vfs::Meta::default() };
    let perm = match acc as u32 {
        O_RDONLY => crate::cred::R,
        O_WRONLY => crate::cred::W,
        _ => crate::cred::R | crate::cred::W,
    };
    if st.mode & S_IFMT != if dir { vfs::S_IFDIR } else { vfs::S_IFREG } || !me.cred.may(&m, perm, false) {
        return pass(5);
    }
    // いちばん小さい空いた fd をとっておく (表を伸ばすのはふつうの道で)
    let Some(slot) = reserve(files) else {
        return pass(5);
    };
    let key = &norm[..len];
    // 書く口は棚を見ない (棚は読むだけの口のもの)。stat が古いとき (inode を書いたあと) も: 棚から出すときの許しは、この
    // stat で確かめたもの。どちらもふつうの道は覚えなおしてよいので、seen_set はしない。ディレクトリも (棚はふつうのファイルのもの)
    if acc != O_RDONLY as u64 || !fresh || dir {
        if plain && let Some(fd) = crate::fastdir::fast_open(me, slot, key, (st.dev, st.ino), flags, base, mnt, (epoch, ver)) {
            note(7);
            return Some(fd);
        }
        note(4);
        return None;
    }
    let want = (flags & O_LARGEFILE) as u32;
    // 表に置くのも棚のロックの中で (大きなロックの中の shelf_forget が、表と棚をいっしょに見る)。門は棚のロックの前に
    let gate = gate_wait(files);
    let t = files.get();
    let mut shelf = t.shelf.0.lock();
    // はじめに見たあとで、リースを置く人が来たか (Quiet: 数を増やしてから、この棚のロックの中で開いている口を数える)
    if LEASES.load(Relaxed) != 0 {
        drop(shelf);
        drop(gate);
        return pass(5);
    }
    let i = shelf.iter().position(|s| {
        let of = unsafe { &*s.file.as_ptr() };
        s.epoch == epoch && of.flags == want && matches!(&of.kind, Kind::Inode(ino, path) if ino.id().1 == st.ino && path.text().as_bytes() == key && path.clear(vfs::mnt_tag(me), ver))
    });
    let Some(i) = i else {
        drop(shelf);
        drop(gate);
        // 棚になければ、ext4 の名前と inode から新しく (Linux の open と同じく。パスは表の鍵: リンクをたどらずに着いたもの)
        if plain && let Some(fd) = crate::fastdir::fast_open(me, slot, key, (st.dev, st.ino), flags, base, mnt, (epoch, ver)) {
            note(7);
            return Some(fd);
        }
        return pass(4);
    };
    let file = shelf.swap_remove(i).file;
    // 棚のものは自分だけのもの (しまうときに確かめ、棚にあるあいだはだれも見つけられない): 借りずに開きなおしの形に
    let of = unsafe { &mut *file.as_ptr() };
    unshelve(of);
    of.offset = 0;
    of.dirents = None;
    of.reading = false;
    // 開きなおしたので、読む許しを聞くかも開いたいまで決める (file::new と同じ)。中身の前の許しを待つ印があれば
    // 棚は使わない (OPEN_WATCHED)
    of.serial = SERIAL.fetch_add(1, Relaxed);
    of.noperm = crate::vfs::notify::PERM_WATCHED.load(Relaxed) == 0;
    of.hsm = false;
    of.advice = 0;
    let fd = place_locked(&mut t.fds, &t.shelf, slot, file, flags & O_CLOEXEC != 0);
    drop(shelf);
    drop(gate);
    note(0);
    Some(fd as i64)
}

/// 大きなロックなしの作る道 (fastdir.rs) が作ったファイルを、空いている fd に置く (表ごとのスピンロックの中で: 大きなロックの
/// 中の shelf_forget が、表と棚をいっしょに見る)
pub fn fast_install(t: &mut proc::Files, fd: usize, file: FileRef, cloexec: bool) {
    let _shelf = t.shelf.0.lock();
    t.fds[fd] = Some(proc::Fd { file, cloexec });
}

/// 閉じるとき、ふつうの道で片づけるものがある: 持ち主 (F_SETOWN、F_SETSIG) か、見ている人 (Weak: リース、O_ASYNC の表)。
/// 棚にしまうと、閉じたのにリースが残り、同じファイルを開きなおした口が前の持ち主を持っていた
// [lockless]
fn watched(f: &FileRef) -> bool {
    Rc::weak_count(f) != 0 || unsafe { (*f.as_ptr()).fown.is_some() }
}

/// 大きなロックなしの close (syscall::fast): ロック (flock / OFD、この表の POSIX のロック) も IN_OPEN / IN_CLOSE の見張りも
/// ないもの。自分だけが持っている、棚にしまってよいファイル (OpenFile::reuse) なら、表から外して棚に (落とさないので、
/// 後片づけはいらない)。書いた口などは、その場で落とせるもの (put_down) だけ。ほかは None (ふつうの道へ)
// [lockless]
pub fn fast_close(me: &proc::Proc, fd: u64) -> Option<i64> {
    use core::sync::atomic::Ordering::Relaxed;
    let files = me.files.as_ref()?;
    if OPEN_WATCHED.load(Relaxed) != 0 || crate::debug::FAIL_ON.load(Relaxed) {
        return None;
    }
    if !files.private() {
        return fast_close_shared(files, fd);
    }
    let t = files.get();
    let slot = t.fds.get_mut(fd as usize)?;
    let f = &slot.as_ref()?.file;
    let of = unsafe { &*f.as_ptr() };
    if of.locked || watched(f) || t.posix_locked || CLOSED_N.load(Relaxed) >= CLOSED_MAX {
        note(6);
        return None;
    }
    if !(of.reuse != 0 || quiet_dir(of)) {
        // 書いた口など: 棚にはしまわず、その場で落とせるものだけ
        let Some(_e) = put_down(f) else {
            note(6);
            return None;
        };
        let file = {
            let _s = t.shelf.0.lock();
            take_last(t.fds.get_mut(fd as usize)?)?
        };
        t.freed(fd as usize);
        put_away(file);
        return Some(0);
    }
    let mut shelf = t.shelf.0.lock();
    // 消されていないか (shelve) と、自分だけが持っていることは棚のロックの中で見る (ほかのプロセスの表を読む procfs や
    // pidfd_getfd は、このロックの中で写す: Files::get_other)
    let file = slot.take()?.file;
    t.freed(fd as usize);
    let of = unsafe { &*file.as_ptr() };
    let out = if of.reuse != 0 && Rc::strong_count(&file) == 1 && shelve(of) {
        // 棚がいっぱいなら、いちばん前にしまったものを落とす (前は、いっぱいになるとふつうの道へ行っていた: ちがうファイルを
        // 次々に開いて閉じるもの (木をたどるもの) は、9 つめから、閉じるたびに大きなロックを取っていた)
        let old = (shelf.len() >= SHELF_MAX).then(|| shelf.remove(0).file);
        shelf.push(Shelved { file, epoch: crate::statc::epoch() });
        if let Some(f) = &old {
            unshelve(unsafe { &*f.as_ptr() });
        }
        note(2);
        old
    } else {
        Some(file)
    };
    drop(shelf);
    if let Some(f) = out {
        put_away(f);
    }
    Some(0)
}

/// 大きなロックなしの unlink (fastdir::fast_unlink) の前に: 消すファイル (畳んだパス dir の中の name) を、自分の棚が持っていれば手放す。
/// 持っているあいだは「使っている人がいる」ので、作って、書いて、読んで、すぐ消すもの (コンパイラや git の一時ファイル) は、いつも
/// ふつうの道で消していた
pub fn shelf_let_go(me: &proc::Proc, dir: &[u8], name: &str) {
    use core::sync::atomic::Ordering::Relaxed;
    let Some(files) = me.files.as_ref().filter(|_| SHELVED.load(Relaxed) != 0) else { return };
    let mut shelf = files.get().shelf.0.lock();
    let it = shelf.iter().position(|s| {
        let of = unsafe { &*s.file.as_ptr() };
        matches!(&of.kind, Kind::Inode(_, path) if path.text().as_bytes().strip_prefix(dir).is_some_and(|p| p.strip_prefix(b"/").unwrap_or(p) == name.as_bytes()))
    });
    let Some(i) = it else { return };
    let file = shelf.swap_remove(i).file;
    drop(shelf);
    unshelve(unsafe { &*file.as_ptr() });
    put_away(file);
}

/// 表から大きなロックなしで外した OpenFile を、ここで落とす (fast_drop)。できなければ CLOSED に (次に大きなロックを取った人が
/// 落とす)
// [lockless]
fn put_away(file: FileRef) {
    use core::sync::atomic::Ordering::Relaxed;
    match fast_drop(file) {
        Ok(()) => {
            FAST_CLOSE_SHARED.count(5);
        }
        Err(file) => {
            CLOSED.lock().0.push(file);
            CLOSED_N.fetch_add(1, Relaxed);
        }
    }
}

/// 開いたファイルを、大きなロックなしで落とす (Linux の __fput も、大きなロックはない)。落とせるのは、参照がこれだけ (もう表に
/// ないので、増やせる人はいない) で、落とすときにすること (Drop for OpenFile) が、数を減らすのとメモリを返すのだけのもの:
/// ロックもリースも見張りも持ち主 (F_SETOWN) もない、ext4 と tmpfs の、消されていないファイルとディレクトリ。だめならそのまま返す。
/// 前は 256 こまでためて、大きなロックの中でまとめて落としていた: 落としているあいだ (0.2 ms ほど)、同じ表のほかのスレッドの
/// close が待ちきれずに大きなロックに並び、それをまたほかの close が待った (4 つのスレッドが 25 万のファイルを開いて閉じると、
/// 3 秒のときと 20 秒のときがあった)
// [lockless]
fn fast_drop(file: FileRef) -> Result<(), FileRef> {
    let Some(guard) = droppable(&file) else { return Err(file) };
    // lockless-ok: 上で確かめたので、Drop for OpenFile と、ExtInode や TmpInode の Drop は、数 (atomic か帳簿のロックの中) とヒープだけ
    drop(file);
    drop(guard);
    Ok(())
}

/// fast_drop で落としてよいか。よければ、落とし終わるまで持つロック (Inode::fast_release)
// [lockless]
fn droppable(file: &FileRef) -> Option<crate::smp::FsGuard> {
    use core::sync::atomic::Ordering::{Acquire, Relaxed};
    if Rc::strong_count(file) != 1 || Rc::weak_count(file) != 0 {
        return None;
    }
    // 数を 1 まで減らした人 (大きなロックの中) が、その前にしたことを見る
    core::sync::atomic::fence(Acquire);
    let of = unsafe { &*file.as_ptr() };
    let Kind::Inode(ino, _) = &of.kind else { return None };
    if of.locked || of.label.is_some() || of.fown.is_some() || of.fifo.is_some() || LEASES.load(Relaxed) != 0 || OPEN_WATCHED.load(Relaxed) != 0 || Rc::strong_count(ino) != 1 || Rc::weak_count(ino) != 0 {
        return None;
    }
    // 消した名前の最後の口 (vfs::notify::node_closed の gone) も、ここで断る
    ino.fast_release()
}

/// 大きなロックなしで閉じるもののうち、棚にしまわないもの (書ける口、消さずに開きなおしたもの): 表から外したらすぐ落とせる
/// (droppable) ものだけ。書ける口なら、閉じるときの仕事 (先取りを返す。Linux の ext4_release_file) もここで。前は書いて閉じると
/// いつも大きなロックを取り、4 つの CPU が小さいファイルを作るとそこに並んだ
// [lockless]
fn put_down(f: &FileRef) -> Option<crate::smp::FsGuard> {
    // F_NOTIFY の見張りは、閉じると外れる (ふつうの道で)
    if crate::vfs::notify::DNOTIFY.load(core::sync::atomic::Ordering::Relaxed) != 0 {
        return None;
    }
    let e = droppable(f)?;
    let of = unsafe { &*f.as_ptr() };
    if of.writable()
        && let Kind::Inode(ino, _) = &of.kind
    {
        ino.write_closed();
    }
    Some(e)
}

/// slot のファイルを、持っているのが表だけなら外す (棚のロックの中で: ほかのプロセスの表を読む人は、その中で数を足す)
// [lockless]
fn take_last(slot: &mut Option<proc::Fd>) -> Option<FileRef> {
    let last = slot.as_ref().is_some_and(|s| Rc::strong_count(&s.file) == 1);
    if last { slot.take().map(|s| s.file) } else { None }
}

/// スレッドで分けた表の大きなロックなしの close の数: [0] 閉じた、ふつうの道へ: [1] 同じ表のスレッドが大きなロックを
/// 持っている、[2] ほかの人が表を変えている途中、[3] 閉じられない形 (その場で落とせない、ロック、
/// 開いていない fd)、[4] 落とすのを待つものがたまった。[5] 閉じたもの (分けていない表のものも) のうち、その場で落とした
/// (fast_drop)。/proc/bkl に出す
pub static FAST_CLOSE_SHARED: crate::cell::Tally<6> = crate::cell::Tally::new();

/// 表から大きなロックなしで外したが、その場で落とせなかった (fast_drop) OpenFile (Linux の fput の task_work と delayed_fput)。Rc の数は
/// 大きなロックの中でしか変えないので、ここに移して (数は変えずに)、次に大きなロックを取ったシステムコールのはじめに
/// 落とす (drop_closed)。外したときから、だれも表から引けないので、落とすのが遅れて見えるのは、ファイルの後片づけ
/// (消したファイルの場所が返る) が少しあとになることだけ (IN_CLOSE の見張りがあれば、はじめから閉じない)
static CLOSED: crate::spinlock::SpinLock<Closed> = crate::spinlock::SpinLock::new(Closed(Vec::new()));

/// CLOSED の中身。ほかの CPU へ渡る Rc だが、Rc の数を変える (落とす) のは大きなロックの中の drop_closed だけで、
/// 入れる側 (fast_close_shared) は表から移すだけ (数を変えない)
struct Closed(Vec<FileRef>);
// SAFETY: 上のとおり、Rc の数は大きなロックの中でしか変えない
unsafe impl Send for Closed {}
static CLOSED_N: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// 落とすのを待つものの上限 (大きなロックを取らずに close しつづけても、これ以上はためない)
const CLOSED_MAX: usize = 256;

/// opendir で開いた ext4 と tmpfs のディレクトリ (O_DIRECTORY の読むだけの口): 閉じるときにすることがなく、表から外しておいて
/// あとで落とせばよいもの (CLOSED)。F_NOTIFY の見張り (閉じると外れる) があればふつうの道へ。木をたどるもの (find、du、
/// UE のアセットさがし) は、フォルダの数だけ閉じる
// [lockless]
fn quiet_dir(of: &OpenFile) -> bool {
    of.flags & (abi::O_DIRECTORY | O_ACCMODE | O_PATH) == abi::O_DIRECTORY
        && !of.locked
        && matches!(&of.kind, Kind::Inode(ino, _) if ino.fast_stat())
        && crate::vfs::notify::DNOTIFY.load(core::sync::atomic::Ordering::Relaxed) == 0
}

/// 大きなロックなしの fstat と、newfstatat の AT_EMPTY_PATH (syscall::fast): ext4 と tmpfs のものだけ。開いているあいだ inode は
/// なくならない (門の中か、自分だけの表)。Linux の fstat も、fd から inode を読むだけ
// [lockless]
pub fn fast_fstat(me: &proc::Proc, fd: u64, va: usize) -> Option<i64> {
    if crate::debug::FAIL_ON.load(core::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let files = me.files.as_ref()?;
    let _gate = if files.private() { None } else { Some(files.get().gate.read()?) };
    let f = files.get().get(fd)?;
    // 借りずに: 種類は開いたときのまま
    let of = unsafe { &*f.as_ptr() };
    let Kind::Inode(ino, _) = &of.kind else { return None };
    if of.fifo.is_some() || !ino.fast_stat() {
        return None;
    }
    let st = Stat::of_meta(&ino.fast_meta()?, ino.id().0);
    me.pt().copy_out_nofault(va, &st.to_bytes()).then_some(0)
}

/// スレッドで分けた表の close (fast_close から): 読むだけの口のふつうのファイル (reuse の印) か、その場で落とせるもの (put_down)
/// を、表から外して落とす (put_away)。表を読む人とは:
/// - 大きなロックの中で読む人 (同じ表のスレッド。file_of で OpenFile を写す: 門を通らない) とは、表の箱
///   (smp::FILES_WRITING) に印を立ててから、大きなロックの持ち主の表 (smp::bkl_files) が自分の表なら入らない。大きなロックの
///   側は、持ち主の表を置いてから箱の印が消えるのを待つ (vm::PageTable::write_enter と同じ形)
/// - 大きなロックなしで読む人 (門の users) とは、門を書く側で通って (proc::Gate::try_write: 変える人は 1 人ずつ。大きな
///   ロックの中の set や、ほかのプロセスの表に置く seccomp の addfd とも)、見ている人がいなくなるのを待つ
/// - ほかのプロセスの表を読む人 (procfs、pidfd_getfd: Files::get_other) とは、棚のロックの中で外す
// [lockless]
fn fast_close_shared(files: &proc::Shared<proc::Files>, fd: u64) -> Option<i64> {
    use core::sync::atomic::Ordering::{Relaxed, SeqCst};
    let note = |i: usize| {
        FAST_CLOSE_SHARED.count(i);
        None
    };
    if CLOSED_N.load(Relaxed) >= CLOSED_MAX {
        return note(4);
    }
    let id = files.id();
    let b = crate::smp::files_box(id);
    b.fetch_add(1, SeqCst);
    core::sync::atomic::fence(SeqCst);
    // 同じ表のスレッドが大きなロックを持っていれば、印を下ろして、放すのを少し待って (vm::spin_until) 1 度だけやりなおす
    // (rg -j4 は、ほかのスレッドがはじめて開くファイルで大きなロックを持つあいだに閉じることが多い。すぐふつうの道へ
    // 行くと、その大きなロックに並ぶ)
    if crate::smp::bkl_files() == id {
        b.fetch_sub(1, SeqCst);
        if !crate::vm::spin_until(|| crate::smp::bkl_files() != id) {
            return note(1);
        }
        b.fetch_add(1, SeqCst);
        core::sync::atomic::fence(SeqCst);
    }
    let r = if crate::smp::bkl_files() == id {
        note(1)
    } else {
        let t = files.get();
        match t.gate.try_write() {
            None => note(2),
            Some(w) => {
                // 借りずに見る (ほかのスレッドが大きなロックなしで読んでいたかもしれないが、もう門の外)
                let (mut ok, mut last) = (false, None);
                if let Some(s) = t.get(fd)
                    && !t.posix_locked
                {
                    let of = unsafe { &*s.as_ptr() };
                    ok = !of.locked && !watched(s);
                    if ok && !(of.reuse != 0 || quiet_dir(of)) {
                        last = put_down(s);
                        ok = last.is_some();
                    }
                }
                let taken = {
                    let _s = t.shelf.0.lock();
                    let f = match t.fds.get_mut(fd as usize) {
                        Some(slot) if ok && last.is_some() => take_last(slot),
                        Some(slot) if ok => slot.take().map(|s| s.file),
                        _ => None,
                    };
                    if f.is_some() {
                        t.freed(fd as usize);
                    }
                    f
                };
                drop(w);
                match taken {
                    Some(f) => {
                        put_away(f);
                        FAST_CLOSE_SHARED.count(0);
                        Some(0)
                    }
                    None => note(3),
                }
            }
        }
    };
    b.fetch_sub(1, SeqCst);
    r
}

/// 大きなロックの中で (システムコールのはじめ): fast_close_shared が外した OpenFile を落とす (最後の参照なら、そこで
/// 閉じたあとの片づけ)。落とすのは CLOSED のロックの外で
pub fn drop_closed() {
    use core::sync::atomic::Ordering::Relaxed;
    if CLOSED_N.load(Relaxed) == 0 {
        return;
    }
    let v = core::mem::take(&mut CLOSED.lock().0);
    CLOSED_N.fetch_sub(v.len(), Relaxed);
    drop(v);
}

/// 大きなロックの中で: 棚から、which が真のものを捨てる (みなの表の)。捨てた OpenFile はそこで落ちる
fn shelf_drop(mut which: impl FnMut(&OpenFile) -> bool) {
    if SHELVED.load(core::sync::atomic::Ordering::SeqCst) == 0 {
        return;
    }
    let mut out: Vec<FileRef> = Vec::new();
    proc::each_files(|t| {
        let mut shelf = t.shelf.0.lock();
        let mut i = 0;
        while i < shelf.len() {
            if which(&shelf[i].file.borrow()) {
                out.push(shelf.swap_remove(i).file);
            } else {
                i += 1;
            }
        }
    });
    out.iter().for_each(|f| unshelve(&f.borrow()));
    // 落とすのは棚のロックの外で (OpenFile と inode の後片づけは大きなロックの中の仕事)
    drop(out);
}

/// 大きなロックの中で: f を閉じても棚にはしまわない (epoll に入れたものなど、落ちることを見ている人がいる)
pub fn no_reuse(f: &FileRef) {
    f.borrow_mut().reuse = 0;
}

/// inode id のリンクが 0 になる (消した、上書きした): 棚のものを捨てる (ほかに開いている人がいなければ、そこで片づく)。
/// いま開いているもの (消したあとも読める) も、閉じたら棚にはしまわない (しまうと、消したファイルの場所が返らない: 版で見分ける)
pub fn shelf_forget(id: (usize, u64)) {
    use core::sync::atomic::Ordering::SeqCst;
    let b = id_box(id);
    b.gone.fetch_add(2, SeqCst);
    if b.shelved.load(SeqCst) == 0 {
        return;
    }
    shelf_drop(|of| matches!(&of.kind, Kind::Inode(ino, _) if ino.id() == id));
}

/// 棚をみな空に (umount、IN_OPEN / IN_CLOSE の見張りを置くとき)
pub fn shelf_flush_all() {
    shelf_drop(|_| true);
}

/// 大きなロックの中の close から: 自分の棚の、マウントが変わる前のもの (もう使えない) を捨てる。いっぱいなら、
/// いちばん古いものも (名前を変えたものなど、もう開かれないものが棚をふさがないように)
pub fn shelf_prune(t: &mut proc::Files) {
    let epoch = crate::statc::epoch();
    // 棚の Vec はその場で (前は閉じるたびに Vec を 3 つ作りなおし、棚の場所も手放していた)。落とすのは棚のロックの外で
    let (oldest, stale) = {
        let mut shelf = t.shelf.0.lock();
        let fresh = shelf.iter().all(|s| s.epoch == epoch);
        if shelf.len() < SHELF_MAX && fresh {
            return;
        }
        let stale: Vec<FileRef> = if fresh { Vec::new() } else { shelf.extract_if(.., |s| s.epoch != epoch).map(|s| s.file).collect() };
        let oldest = (shelf.len() >= SHELF_MAX).then(|| shelf.remove(0).file);
        (oldest, stale)
    };
    stale.iter().chain(&oldest).for_each(|f| unshelve(&f.borrow()));
}

/// fd から読む。眠るかもしれないものは OpenFile を借りたまま眠らない
/// (同じ OpenFile を共有する他のプロセスが poll や read をできるように)
/// 読む前の許し (Linux の rw_verify_area と iterate_dir の fsnotify_file_perm: FAN_ACCESS_PERM)。ふつうのファイルと
/// ディレクトリの口だけ。知らせで開いた口 (nonotify) と、開いたときに許しを待てるグループがなかった口 (noperm) は聞かない
pub fn access_perm(f: &FileRef) -> Result<(), i64> {
    if crate::vfs::notify::PERM_WATCHED.load(core::sync::atomic::Ordering::Relaxed) == 0 {
        return Ok(());
    }
    let (ino, path) = {
        let b = f.borrow();
        if b.nonotify || b.noperm {
            return Ok(());
        }
        match &b.kind {
            Kind::Inode(i, p) => (i.clone(), p.here().into_owned()),
            _ => return Ok(()),
        }
    };
    crate::vfs::notify::perm(&path, &ino, crate::vfs::notify::FS_ACCESS_PERM)
}

/// 読む・書く前の許し (Linux の rw_verify_area の fsnotify_file_area_perm): 開いたときに中身の前の許しを待つ印があった口
/// (hsm) は、まず pos から count を聞く (FAN_PRE_ACCESS)。読むなら、それから FAN_ACCESS_PERM (access_perm と同じ口だけ)
pub fn rw_perm(f: &FileRef, write: bool, pos: u64, count: usize) -> Result<(), i64> {
    if crate::vfs::notify::PERM_WATCHED.load(core::sync::atomic::Ordering::Relaxed) == 0 {
        return Ok(());
    }
    let (ino, path, hsm) = {
        let b = f.borrow();
        if b.nonotify || b.noperm {
            return Ok(());
        }
        match &b.kind {
            Kind::Inode(i, p) => (i.clone(), p.here().into_owned(), b.hsm),
            _ => return Ok(()),
        }
    };
    if hsm {
        crate::vfs::notify::pre(&path, &ino, pos, count)?;
    }
    if write {
        return Ok(());
    }
    crate::vfs::notify::perm(&path, &ino, crate::vfs::notify::FS_ACCESS_PERM)
}

/// ファイルを写す前の許し (Linux の fsnotify_mmap_perm: 中身の前の許しだけ。写すところ off から len)
pub fn mmap_perm(f: &FileRef, off: usize, len: usize) -> Result<(), i64> {
    if crate::vfs::notify::PRE_WATCHED.load(core::sync::atomic::Ordering::Relaxed) == 0 {
        return Ok(());
    }
    let (ino, path) = {
        let b = f.borrow();
        if b.nonotify || !b.hsm {
            return Ok(());
        }
        match &b.kind {
            Kind::Inode(i, p) => (i.clone(), p.here().into_owned()),
            _ => return Ok(()),
        }
    };
    crate::vfs::notify::pre(&path, &ino, off as u64, len)
}

pub fn read(f: &FileRef, dst: &mut [u8]) -> Result<usize, i64> {
    read_opt(f, dst, false)
}

/// fd の開いたファイル (Linux の fdget: O_PATH で開いたものは見えずに EBADF。inotify、epoll、timerfd の fd など)
pub fn fget(fd: u64) -> Result<FileRef, i64> {
    let f = proc::current().files().get(fd).cloned().ok_or(-EBADF)?;
    if f.borrow().flags & O_PATH != 0 {
        return Err(-EBADF);
    }
    Ok(f)
}

/// read と write の口のしらべ (Linux の vfs_read / vfs_write、vfs_readv / vfs_writev のはじめ): 読めない
/// (書けない) 口は EBADF、read (write) のないものは EINVAL
pub fn rw_mode(f: &FileRef, write: bool) -> Result<(), i64> {
    let b = f.borrow();
    if !(if write { b.writable() } else { b.readable() }) {
        return Err(-EBADF);
    }
    if !b.kind.can_rw(write) {
        return Err(crate::why::inval());
    }
    Ok(())
}

pub fn write(f: &FileRef, src: &[u8]) -> Result<usize, i64> {
    write_opt(f, src, false)
}

/// dontwait なら O_NONBLOCK がなくても待たない (recv/send の MSG_DONTWAIT)
pub fn read_opt(f: &FileRef, dst: &mut [u8], dontwait: bool) -> Result<usize, i64> {
    let stream = {
        let mut b = f.borrow_mut();
        if !b.readable() {
            return Err(-EBADF);
        }
        // recvmmsg がとっておいたエラー (recv_err)
        if b.recv_err != 0 {
            return Err(core::mem::take(&mut b.recv_err));
        }
        b.stream()
    };
    match stream {
        Some((Kind::PipeWrite(_), _)) => Err(-EBADF),
        Some((k, nonblock)) => {
            let n = read_stream(&k, dst, nonblock || dontwait)?;
            fifo_used(&f.borrow(), n, false);
            Ok(n)
        }
        None => {
            // ページキャッシュを通すふつうのファイル (ext4): 借りたままディスクを待たない (眠ることがある)
            let inode = {
                let b = f.borrow();
                match &b.kind {
                    Kind::Inode(ino, path) if ino.page_cacheable() || ino.sleeps() => Some((ino.clone(), path.here().into_owned())),
                    _ => None,
                }
            };
            match inode {
                Some((ino, path)) => read_inode_file(f, &ino, &path, dst),
                None => {
                    if let Some(o) = placed(f) {
                        return if f.borrow().readable() { at_offset(f, |off| o.read_at(off, dst)) } else { Err(-EBADF) };
                    }
                    // 文字で作る中身は、口を借りずに先に作る (ほかのプロセスのメモリを読むものは眠ることがある)
                    let _pos = if matches!(f.borrow().kind, Kind::Inode(..)) { Some(pos_hold(f)?) } else { None };
                    text_ahead(f, dst.len())?;
                    f.borrow_mut().read(dst)
                }
            }
        }
    }
}

/// 開いたファイル f の位置をにぎったまま (ほかの read は read_inode_file で待つ。Linux の f_pos_lock) g を動かす: 長い read の
/// とちゅうで大きなロックをゆずるとき (sysfile の read_flags と pause) に。もうほかの人がにぎっていれば、そのまま
pub fn hold_pos(f: &FileRef, g: impl FnOnce()) {
    if f.borrow().reading {
        return g();
    }
    f.borrow_mut().reading = true;
    g();
    f.borrow_mut().reading = false;
    proc::wakeup(Rc::as_ptr(f) as *const u8 as usize);
}

/// /proc などの文字の中身を、いまの位置から want バイトの分、先に作って、開いた口に持たせておく (read_text がそのまま切って渡す)
fn text_ahead(f: &FileRef, want: usize) -> Result<(), i64> {
    let (ino, off, mut text) = {
        let b = &mut *f.borrow_mut();
        match &b.kind {
            Kind::Inode(ino, _) => (ino.clone(), b.offset, b.text.take()),
            _ => return Ok(()),
        }
    };
    let r = fill(&mut text, &ino, off, want);
    f.borrow_mut().text = text;
    r.unwrap_or(Ok(()))
}

/// 開いたファイル f の位置で io をして、できた分だけ進める。借りずにするので、io は眠ってよい。同じ開いたファイルの位置を使う
/// ほかの人とは順番に (Linux の f_pos_lock)
fn at_offset(f: &FileRef, io: impl FnOnce(usize) -> Result<usize, i64>) -> Result<usize, i64> {
    let _pos = pos_hold(f)?;
    let off = f.borrow().offset;
    let r = io(off);
    if let Ok(n) = r {
        f.borrow_mut().offset = off + n;
    }
    r
}

/// 位置のある装置 (ディスクなど: FileOps::seekable)。読み書きは眠るので、開いたファイルを借りずに
fn placed(f: &FileRef) -> Option<Rc<dyn FileOps>> {
    match &f.borrow().kind {
        Kind::Ops(o) if o.seekable() => Some(o.clone()),
        _ => None,
    }
}

/// ふつうのファイルを、開いたファイル f のオフセットから読む。ディスクを待つあいだ眠ることがある
/// (そのあいだ大きなロックはほかの CPU が使える)。同じ開いたファイルを読むほかの人とは順番に
fn read_inode_file(f: &FileRef, ino: &InodeRef, path: &str, dst: &mut [u8]) -> Result<usize, i64> {
    let r = at_offset(f, |off| read_sleepable(ino, off, dst));
    if let Ok(n) = r
        && n > 0
        && !f.borrow().nonotify
    {
        crate::vfs::notify::file_event(path, ino, crate::vfs::notify::IN_ACCESS);
    }
    if !dst.is_empty() {
        let flags = f.borrow().flags;
        vfs::file_accessed(ino, path, flags);
    }
    r
}

/// 開いたファイルの位置を使っているあいだ (Linux の f_pos_lock): 眠って読み書きするあいだに、ほかの人が同じ位置から読み書き
/// したり、位置を動かしたりしないように。落とすと次の人を起こす
struct PosHeld<'a>(&'a FileRef);

impl Drop for PosHeld<'_> {
    fn drop(&mut self) {
        self.0.borrow_mut().reading = false;
        proc::wakeup(Rc::as_ptr(self.0) as *const u8 as usize);
    }
}

fn pos_hold(f: &FileRef) -> Result<PosHeld<'_>, i64> {
    pos_wait(f)?;
    f.borrow_mut().reading = true;
    Ok(PosHeld(f))
}

/// ほかの人が f の位置を使っていれば、終わるまで待つ
pub fn pos_wait(f: &FileRef) -> Result<(), i64> {
    while f.borrow().reading {
        proc::sleep(Rc::as_ptr(f) as *const u8 as usize)?;
    }
    Ok(())
}

/// ページキャッシュを通して読む。キャッシュにないところはディスクを眠って待つ (proc::io_sleepable)。
/// 眠っているあいだにファイルシステムが書きかえられたら (vfs::ERETRY) 頭から読みなおす (読んだものはキャッシュに入って
/// いるので、やりなおすたびに先へ進む)。先読みの大きさの半分ずつしか進まないと見ても終わるはずの回数をこえたら眠らずに
/// やりなおした数 (/proc/bkl)
pub static IO_RETRIES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn read_sleepable(ino: &InodeRef, off: usize, dst: &mut [u8]) -> Result<usize, i64> {
    // 答えを待って眠るもの (FUSE): 借りずに、そのまま
    if !ino.page_cacheable() {
        return ino.read_at(off, dst);
    }
    // 起動のとき (init の exec) は、まだ眠れるプロセスがない
    if proc::try_current().is_none() || proc::awake_on() {
        return crate::vm::read_cached(ino, off, dst);
    }
    crate::vm::free_room(dst.len().min(256 << 10));
    for _ in 0..16 + (dst.len() >> 16) {
        match proc::io_sleepable(|| crate::vm::read_cached(ino, off, dst)) {
            Err(e) if e == -crate::vfs::ERETRY => {
                IO_RETRIES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                continue;
            }
            // 覚えておくページがない: 空くのを待ってから
            Err(e) if e == -vfs::ENOSPC && crate::oom::relieve() => continue,
            r => return r,
        }
    }
    crate::vm::read_cached(ino, off, dst)
}

pub fn write_opt(f: &FileRef, src: &[u8], dontwait: bool) -> Result<usize, i64> {
    write_opt2(f, src, dontwait, None)
}

/// append: Some(true) なら終わりに (pwritev2 の RWF_APPEND)、Some(false) なら O_APPEND でも位置に (RWF_NOAPPEND)、
/// None なら開いたときの O_APPEND のとおり
pub fn write_opt2(f: &FileRef, src: &[u8], dontwait: bool, append: Option<bool>) -> Result<usize, i64> {
    let stream = {
        let b = f.borrow();
        if !b.writable() {
            return Err(-EBADF);
        }
        b.stream()
    };
    match stream {
        Some((Kind::PipeRead(_), _)) => Err(-EBADF),
        Some((k, nonblock)) => {
            let flags = f.borrow().flags;
            let n = write_stream(&k, src, nonblock || dontwait, flags)?;
            fifo_used(&f.borrow(), n, true);
            Ok(n)
        }
        None => {
            // 答えを待って眠るもの (FUSE) と、まるごと受けとって長くかかることがあるもの (cgroup の memory.high と memory.reclaim
            // は、空くまで回収して、ゆずって、眠る): 借りたまま眠らない
            let sleepy = match &f.borrow().kind {
                Kind::Inode(ino, path) if ino.sleeps() || ino.whole_write() => Some((ino.clone(), path.here().into_owned())),
                _ => None,
            };
            if let Some((ino, path)) = sleepy {
                let _pos = pos_hold(f)?;
                return write_sleepy(f, &ino, &path, src, append);
            }
            if let Some(o) = placed(f) {
                return at_offset(f, |off| o.write_at(off, src));
            }
            let _pos = if matches!(f.borrow().kind, Kind::Inode(..)) { Some(pos_hold(f)?) } else { None };
            // 書くのに要るブロックを、開いたファイルを借りる前に
            let ahead = match &*f.borrow() {
                o => match &o.kind {
                    Kind::Inode(ino, _) if ino.page_cacheable() => Some((ino.clone(), (!append.unwrap_or(o.flags & O_APPEND != 0)).then_some(o.offset))),
                    _ => None,
                },
            };
            if let Some((ino, off)) = ahead {
                ino.ready(vfs::Soon::Write(off, src.len()));
            }
            f.borrow_mut().write_append(src, append)
        }
    }
}

/// 眠る inode に書く (OpenFile::write_append と同じ決まりで、開いたファイルを借りずに)
fn write_sleepy(f: &FileRef, ino: &InodeRef, path: &str, src: &[u8], append: Option<bool>) -> Result<usize, i64> {
    if src.is_empty() && !ino.writes_empty() {
        return Ok(0);
    }
    let (flags, off, nonotify) = {
        let mut b = f.borrow_mut();
        b.text = None;
        (b.flags, b.offset, b.nonotify)
    };
    let append = append.unwrap_or(flags & O_APPEND != 0);
    let off = if append { ino.meta().size as usize } else { off };
    let src = &src[..vfs::fsize_write(ino, off, src.len())?];
    // setuid / setgid は呼ぶ側 (sysfile::write) が入れ物を写す前に落としている (2 回たずねない)
    let (n, off) = if append { ino.write_append(src)? } else { (ino.write_at(off, src)?, off) };
    f.borrow_mut().offset = off + n;
    if !nonotify {
        crate::vfs::notify::file_event(path, ino, crate::vfs::notify::IN_MODIFY);
    }
    Ok(n)
}

fn read_stream(k: &Kind, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
    match k {
        Kind::Tty(t) => tty::read(t, dst, nonblock),
        Kind::PtyMaster(t) => tty::master_read(t, dst, nonblock),
        Kind::PipeRead(p) | Kind::PipeRw(p) => Pipe::read_ex(p, dst, false, nonblock),
        Kind::Ops(o) => o.read(dst, nonblock),
        _ => Err(-EBADF),
    }
}

/// 名前つきのパイプ (FIFO) を n バイト読み書きした: その inode の時刻と知らせ (Linux の fifo_pipe_read の
/// file_accessed、fifo_pipe_write の file_update_time、vfs_read / vfs_write の fsnotify_access /
/// fsnotify_modify)。FIFO でなければ何もしない
fn fifo_used(f: &OpenFile, n: usize, write: bool) {
    let Some((ino, path)) = &f.fifo else { return };
    if n == 0 {
        return;
    }
    let path = &*path.here();
    if !write {
        vfs::file_accessed(ino, path, f.flags);
    } else {
        // mtime と ctime が、いま (そのファイルシステムの細かさで) でなければ (Linux の need_cmtime_update)。読むだけの
        // マウントでは変えない (mnt_get_write_access がしくじれば 0)
        use crate::timer::{coarse_epoch_ns, stamp_ns};
        let gran = ino.atime_gran().max(1);
        let now = if gran >= 1_000_000_000 { coarse_epoch_ns() } else { stamp_ns() };
        let now = now - now % gran;
        let m = ino.meta();
        if (m.mtime != now || m.ctime != now) && vfs::check_writable(path.trim_start_matches('/')).is_ok() {
            let _ = ino.set_times(None, Some(now));
        }
    }
    if !f.nonotify {
        vfs::notify::file_event(path, ino, if write { vfs::notify::IN_MODIFY } else { vfs::notify::IN_ACCESS });
    }
}

fn write_stream(k: &Kind, src: &[u8], nonblock: bool, flags: u32) -> Result<usize, i64> {
    match k {
        Kind::Tty(t) => tty::write(t, src, nonblock),
        Kind::PtyMaster(t) => tty::master_write(t, src, nonblock),
        // 名前つきのパイプ (FIFO) の時刻と知らせは呼ぶ側で (fifo_used)。pipe(2) のものは変えない (Linux 6.7 から:
        // anon_pipe_write)
        Kind::PipeWrite(p) | Kind::PipeRw(p) => Pipe::write(p, src, nonblock, flags & abi::O_DIRECT != 0),
        Kind::Ops(o) => o.write(src, nonblock),
        _ => Err(-EBADF),
    }
}

/// Linux (asm-generic) の struct stat
#[derive(Clone, Copy)]
pub struct Stat {
    /// st_dev (stat の形: vfs::encode_dev)。ファイルシステムごと (vfs::fs_dev)
    pub dev: u64,
    pub ino: u64,
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u64,
    pub size: u64,
    pub blocks: u64,
    pub atime: u64,
    pub mtime: u64,
    pub ctime: u64,
    /// 作った時刻 (statx だけ。ないファイルシステムは None)
    pub btime: Option<u64>,
    /// st_blksize (ほとんど 4096。FUSE はサーバーの答え)
    pub blksize: u32,
}

impl Stat {
    pub fn of_inode(i: &InodeRef) -> Stat {
        Stat { blksize: i.blksize(), ..Stat::of_meta(&i.stat_meta(), i.id().0) }
    }

    /// fs はファイルシステムの番号 (InodeRef::id の .0。st_dev になる)
    // [lockless]
    pub fn of_meta(m: &vfs::Meta, fs: usize) -> Stat {
        Stat {
            dev: vfs::st_dev(fs),
            ino: m.ino,
            mode: m.mode,
            nlink: m.nlink,
            uid: m.uid,
            gid: m.gid,
            rdev: m.rdev,
            size: m.size,
            blocks: m.blocks,
            atime: m.atime,
            mtime: m.mtime,
            ctime: m.ctime,
            btime: m.btime,
            blksize: 4096,
        }
    }

    /// ファイルシステムのないもの (anon_inode の dev。ソケットとパイプは呼ぶほうが dev を)
    pub fn dev(mode: u32, rdev: u64) -> Stat {
        Stat { dev: vfs::encode_dev(vfs::ANON_DEV), ino: 0, mode, nlink: 1, uid: 0, gid: 0, rdev, size: 0, blocks: 0, atime: 0, mtime: 0, ctime: 0, btime: None, blksize: 4096 }
    }

    /// 装置のグループ (fs::add_dev_group)
    pub fn group(self, gid: u32) -> Stat {
        Stat { gid, ..self }
    }

    /// st_dev をカーネルの形 (major << 20 | minor) に (fdinfo の sdev)
    pub fn kdev(&self) -> u32 {
        let (ma, mi) = vfs::decode_dev(self.dev);
        ma << 20 | mi
    }


    // [lockless]
    pub fn to_bytes(&self) -> [u8; abi::STAT_SIZE] {
        abi::stat_bytes(self)
    }

    /// struct statx (STATX_BASIC_STATS と、マウントの番号)
    /// statx の答え。mask は頼まれたもの。mg (ext4 と tmpfs: Linux の multigrain の時刻) なら、mtime も ctime も
    /// 頼まれていなければ、その 2 つは出さない (Linux の fill_mg_cmtime)。mnt はそのものがあるマウント (番号、その根か:
    /// vfs::mount_of)。stx_mnt_id はいつも (STATX_MNT_ID_UNIQUE を頼まれればその番号で)、根なら STATX_ATTR_MOUNT_ROOT
    /// (Linux の vfs_statx_path)
    // [lockless]
    pub fn to_statx(&self, mask: u32, mg: bool, mnt: (u64, bool)) -> [u8; 256] {
        const MTIME: u32 = 0x40;
        const CTIME: u32 = 0x80;
        const BTIME: u32 = 0x800;
        const MNT_ID: u32 = 0x1000;
        const MNT_ID_UNIQUE: u32 = 0x4000;
        const ATTR_MOUNT_ROOT: u64 = 0x2000;
        let cm = !mg || mask & (MTIME | CTIME) != 0;
        let mut b = [0u8; 256];
        // stx_mask = STATX_BASIC_STATS (と、なければ mtime / ctime をのぞく) とマウントの番号
        let unique = mask & MNT_ID_UNIQUE != 0;
        let got = (if cm { 0x7ffu32 } else { 0x7ff & !(MTIME | CTIME) }) | if unique { MNT_ID_UNIQUE } else { MNT_ID };
        b[0..4].copy_from_slice(&got.to_le_bytes());
        b[8..16].copy_from_slice(&(if mnt.1 { ATTR_MOUNT_ROOT } else { 0 }).to_le_bytes());
        b[56..64].copy_from_slice(&ATTR_MOUNT_ROOT.to_le_bytes());
        b[144..152].copy_from_slice(&(if unique { vfs::unique_mnt_id(mnt.0) } else { mnt.0 }).to_le_bytes());
        b[4..8].copy_from_slice(&self.blksize.to_le_bytes());
        b[16..20].copy_from_slice(&self.nlink.to_le_bytes());
        b[20..24].copy_from_slice(&crate::ns::show_uid(self.uid).to_le_bytes());
        b[24..28].copy_from_slice(&crate::ns::show_gid(self.gid).to_le_bytes());
        b[28..30].copy_from_slice(&(self.mode as u16).to_le_bytes());
        b[32..40].copy_from_slice(&self.ino.to_le_bytes());
        b[40..48].copy_from_slice(&self.size.to_le_bytes());
        b[48..56].copy_from_slice(&self.blocks.to_le_bytes());
        // atime, ctime, mtime と、頼まれて、あれば btime (Linux の ext4_getattr と shmem_getattr)
        let put = |b: &mut [u8; 256], off: usize, ns: u64| {
            b[off..off + 8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
            b[off + 8..off + 12].copy_from_slice(&((ns % 1_000_000_000) as u32).to_le_bytes());
        };
        let times: &[(usize, u64)] = if cm { &[(64, self.atime), (96, self.ctime), (112, self.mtime)] } else { &[(64, self.atime)] };
        times.iter().for_each(|&(off, ns)| put(&mut b, off, ns));
        if mask & BTIME != 0
            && let Some(ns) = self.btime
        {
            put(&mut b, 80, ns);
            b[0..4].copy_from_slice(&(got | BTIME).to_le_bytes());
        }
        // st_rdev と同じ番号 (makedev の形) を major / minor に
        let d = self.rdev;
        let major = ((d >> 32) & 0xffff_f000) | ((d >> 8) & 0xfff);
        let minor = ((d >> 12) & 0xffff_ff00) | (d & 0xff);
        b[128..132].copy_from_slice(&(major as u32).to_le_bytes());
        b[132..136].copy_from_slice(&(minor as u32).to_le_bytes());
        let (dma, dmi) = vfs::decode_dev(self.dev);
        b[136..140].copy_from_slice(&dma.to_le_bytes());
        b[140..144].copy_from_slice(&dmi.to_le_bytes());
        b
    }
}

impl OpenFile {
    /// 読める口か (O_RDONLY か O_RDWR。Linux の FMODE_READ: O_PATH と、O_ACCMODE (3) で開いたもの (ioctl だけ) は読めない)
    // [lockless]
    pub fn readable(&self) -> bool {
        self.flags & O_PATH == 0 && matches!(self.flags & O_ACCMODE, O_RDONLY | O_RDWR)
    }

    /// 書ける口か (O_WRONLY か O_RDWR)
    // [lockless]
    pub fn writable(&self) -> bool {
        self.flags & O_PATH == 0 && matches!(self.flags & O_ACCMODE, O_WRONLY | O_RDWR)
    }

    pub fn read(&mut self, dst: &mut [u8]) -> Result<usize, i64> {
        if !self.readable() {
            return Err(-EBADF);
        }
        match &self.kind {
            Kind::Null => Ok(0),
            Kind::Zero => {
                dst.fill(0);
                Ok(dst.len())
            }
            // /dev/random と /dev/urandom: rand の ChaCha20 (どちらも待たない)
            Kind::Random => {
                crate::rand::fill(dst);
                Ok(dst.len())
            }
            Kind::Inode(ino, path) => {
                // ext4 のふつうのファイルはページキャッシュを通す (次からロックなしで読めるように)
                let off = self.offset;
                let n = if ino.page_cacheable() {
                    crate::vm::read_cached(ino, self.offset, dst)?
                } else {
                    read_text(&mut self.text, ino, self.offset, dst).unwrap_or_else(|| ino.read_at(self.offset, dst))?
                };
                self.offset += n;
                if !dst.is_empty()
                    && let Some((ev, _)) = ino.poll_event()
                    && ino.poll_seen(off, n)
                {
                    self.seen_event = ev;
                }
                if n > 0 && !self.nonotify {
                    crate::vfs::notify::file_event(&path.here(), ino, crate::vfs::notify::IN_ACCESS);
                }
                // atime (ext4 はふつう read_inode_file で。ここは開いたファイルを借りたままなので、書くと眠るかもしれない
                // ext4 は見ない: module.rs の finit_module)
                if !dst.is_empty() && !ino.page_cacheable() {
                    vfs::file_accessed(ino, &path.here(), self.flags);
                }
                Ok(n)
            }
            Kind::Ops(o) if o.seekable() => {
                let n = o.read_at(self.offset, dst)?;
                self.offset += n;
                Ok(n)
            }
            Kind::PipeWrite(_) => Err(-EBADF),
            // landlock の決まりの束: 読み書きできる口だが、読めない (Linux の fop_dummy_read)
            Kind::Landlock(_) => Err(crate::why::inval()),
            k => {
                let n = read_stream(k, dst, self.flags & O_NONBLOCK != 0)?;
                fifo_used(self, n, false);
                Ok(n)
            }
        }
    }

    /// 待つかもしれないもの (端末、パイプ、ソケット) なら、その中身の写しと O_NONBLOCK
    fn stream(&self) -> Option<(Kind, bool)> {
        let k = match &self.kind {
            Kind::Tty(_) | Kind::PtyMaster(_) | Kind::PipeRead(_) | Kind::PipeWrite(_) | Kind::PipeRw(_) => self.kind.clone(),
            Kind::Ops(o) if o.stream() => self.kind.clone(),
            _ => return None,
        };
        Some((k, self.flags & O_NONBLOCK != 0))
    }

    /// append: write_opt2 と同じ (None なら開いたときの O_APPEND のとおり)
    pub fn write_append(&mut self, src: &[u8], append: Option<bool>) -> Result<usize, i64> {
        if !self.writable() {
            return Err(-EBADF);
        }
        match &self.kind {
            Kind::Null | Kind::Zero => Ok(src.len()),
            // 池にまぜる (だれが書いてもよい。数えはしない: Linux と同じ)
            Kind::Random => {
                crate::rand::mix(src);
                Ok(src.len())
            }
            Kind::Inode(ino, path) => {
                // 0 バイトは何もしない (終わりのずっと先にいても伸ばさない。O_APPEND でも動かない: Linux の
                // generic_write_checks)
                if src.is_empty() && !ino.writes_empty() {
                    return Ok(0);
                }
                // 足すだけのもの (chattr +a) に RWF_NOAPPEND は EPERM (Linux の kiocb_set_rw_flags)
                if append == Some(false) && ino.append_only() {
                    return Err(-crate::cred::EPERM);
                }
                self.text = None;
                let append = append.unwrap_or(self.flags & O_APPEND != 0);
                if append {
                    self.offset = ino.meta().size as usize;
                }
                let src = &src[..vfs::fsize_write(ino, self.offset, src.len())?];
                let src = &src[..vfs::write_sealed(ino, self.offset, src.len())?];
                vfs::drop_privs(ino)?;
                // O_APPEND の書きはじめはファイルシステムが書くときに決める (大きなロックなしの書きたしが、そのあいだに
                // 終わりを伸ばしているかもしれない)
                let n = if append {
                    let (n, at) = ino.write_append(src)?;
                    self.offset = at;
                    n
                } else {
                    ino.write_at(self.offset, src)?
                };
                self.offset += n;
                if !self.nonotify {
                    crate::vfs::notify::file_event(&path.here(), ino, crate::vfs::notify::IN_MODIFY);
                }
                Ok(n)
            }
            Kind::Ops(o) if o.seekable() => {
                let n = o.write_at(self.offset, src)?;
                self.offset += n;
                Ok(n)
            }
            Kind::PipeRead(_) => Err(-EBADF),
            Kind::Landlock(_) => Err(crate::why::inval()),
            k => {
                let n = write_stream(k, src, self.flags & O_NONBLOCK != 0, self.flags)?;
                fifo_used(self, n, true);
                Ok(n)
            }
        }
    }

    pub fn stat(&self) -> Stat {
        // 名前つきのパイプ (FIFO) はそのファイルシステムの inode (Linux の FIFO の file_inode は ext4 や tmpfs のもの)
        if let Some((i, _)) = &self.fifo {
            return Stat::of_inode(i);
        }
        // デバイスは /dev のノードと同じ ino を見せる (musl の ttyname はそれを比べる)
        if matches!(self.kind, Kind::Tty(_) | Kind::PtyMaster(_) | Kind::Null | Kind::Zero | Kind::Random) || matches!(&self.kind, Kind::Ops(o) if o.opened()) {
            // 部屋の端末 (devpts) は、そこのもの。機械の端末を部屋の中から見たとき、同じ番号の部屋のものとまちがえない
            if let Kind::Tty(t) | Kind::PtyMaster(t) = &self.kind
                && let Some(i) = tty::group_inode(t, matches!(self.kind, Kind::PtyMaster(_)))
            {
                return Stat::of_inode(&i);
            }
            if let Ok(i) = vfs::resolve("", &self.describe(), true).map_err(|_| ()).and_then(|i| if i.own_dev() { Err(()) } else { Ok(i) }) {
                return Stat::of_inode(&i);
            }
        }
        match &self.kind {
            Kind::Tty(t) => Stat::dev(vfs::S_IFCHR | 0o620, tty::rdev(t, false)),
            Kind::PtyMaster(t) => Stat::dev(vfs::S_IFCHR | 0o666, tty::rdev(t, true)),
            Kind::Null => Stat::dev(vfs::S_IFCHR | 0o666, (1 << 8) | 3),
            Kind::Zero => Stat::dev(vfs::S_IFCHR | 0o666, (1 << 8) | 5),
            Kind::Random => Stat::dev(vfs::S_IFCHR | 0o666, (1 << 8) | 9),
            Kind::Inode(ino, _) => Stat::of_inode(ino),
            // ino はパイプごとにちがう番号 (/proc/PID/fd の pipe:[N] と同じ。閉じたパイプの番号も使いまわさない)。
            // diff <(a) <(b) などは dev と ino が同じなら同じファイルとみなす
            Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) => {
                use core::sync::atomic::Ordering::Relaxed;
                Stat { dev: vfs::encode_dev(vfs::PIPE_DEV), ino: p.ino, uid: p.uid.load(Relaxed), gid: p.gid.load(Relaxed), atime: p.mtime.load(Relaxed), mtime: p.mtime.load(Relaxed), ctime: p.ctime.load(Relaxed), ..Stat::dev(S_IFIFO | p.perm.load(Relaxed), 0) }
            }
            // pidfd はプロセス (スレッド) ごとの inode (Linux の pidfs: 同じものを指す pidfd は同じ ino。aios の pid は
            // 使いまわさないので番号そのもの)
            Kind::PidFd(pid) => Stat { dev: vfs::encode_dev(vfs::PIDFS_DEV), ino: *pid as u64, ..Stat::dev(0o700, 0) },
            // 名前のない inode (anon_inode)
            Kind::Landlock(_) | Kind::SeccompNotify(_) => Stat::dev(0o600, 0),
            Kind::Ops(o) => o.stat(),
        }
    }

    /// Linux の f_flags (F_GETFL と /proc/PID/fdinfo の flags)。open で開いたもの (ファイル、デバイス) には、64 ビットの
    /// カーネルがいつも足す O_LARGEFILE を見せる (aios はしまわない: 棚の速い open が口をくらべるので)。O_PATH は O_PATH、
    /// O_DIRECTORY、O_NOFOLLOW、O_EMPTYPATH だけ (Linux の O_PATH_FLAGS)
    pub fn linux_flags(&self) -> u32 {
        use abi::{O_DIRECTORY, O_LARGEFILE, O_NOFOLLOW};
        if self.flags & O_PATH != 0 {
            const O_EMPTYPATH: u32 = 1 << 26;
            return self.flags & (O_PATH | O_DIRECTORY | O_NOFOLLOW | O_EMPTYPATH);
        }
        let opened = matches!(self.kind, Kind::Inode(..) | Kind::Tty(_) | Kind::PtyMaster(_) | Kind::Null | Kind::Zero | Kind::Random) || matches!(&self.kind, Kind::Ops(o) if o.opened());
        self.flags | if opened { O_LARGEFILE } else { 0 }
    }

    /// このファイルのあるマウント (番号、その根か: statx と fdinfo の mnt_id)。開いたときのパスの、いまのプロセスの
    /// マウントの表で (vfs::mount_of)。名前のないもの (パイプ、ソケット、anon_inode、pidfd) は Linux の中のマウントの番号
    pub fn mount(&self) -> (u64, bool) {
        if let Some((_, path)) = &self.fifo {
            return vfs::mount_of(&path.here());
        }
        match &self.kind {
            Kind::Inode(_, path) => vfs::mount_of(path.here().trim_start_matches('/')),
            Kind::PidFd(_) => (vfs::PIDFS_MNT, false),
            Kind::PipeRead(_) | Kind::PipeWrite(_) | Kind::PipeRw(_) => (vfs::PIPE_MNT, false),
            Kind::Landlock(_) | Kind::SeccompNotify(_) => (vfs::ANON_MNT, false),
            Kind::Ops(o) => o.mount(),
            // デバイスは /dev のノードのあるところ
            _ => vfs::mount_of(self.describe().trim_start_matches('/')),
        }
    }

    /// /proc/PID/fdinfo/N の中身 (Linux の seq_show と、ものごとの show_fdinfo)。cloexec はその fd の FD_CLOEXEC
    pub fn fdinfo(&self, cloexec: bool) -> Result<String, i64> {
        const O_CLOEXEC: u32 = 0o2000000;
        let flags = self.linux_flags() | if cloexec { O_CLOEXEC } else { 0 };
        let mut s = alloc::format!("pos:\t{}\nflags:\t0{:o}\nmnt_id:\t{}\nino:\t{}\n", self.offset, flags, self.mount().0, self.stat().ino);
        match &self.kind {
            Kind::PidFd(pid) => s.push_str(&crate::pidfd::fdinfo(*pid, self.flags & PIDFD_THREAD != 0)),
            Kind::Ops(o) => crate::heap::line(&mut s, format_args!("{}", o.fdinfo()?))?,
            _ => {}
        }
        Ok(s)
    }

    /// 状態が変わるたびに増える数 (epoll の EPOLLET 用)。数えていないものは 0
    pub fn event_gen(&self) -> u64 {
        match &self.kind {
            Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) => p.borrow().generation,
            Kind::Ops(o) => o.event_gen(),
            Kind::Tty(t) | Kind::PtyMaster(t) => t.borrow().generation.get(),
            Kind::Inode(ino, _) => ino.poll_event().map_or(0, |e| e.0) + ino.tap().map_or(0, |t| t.count()),
            _ => 0,
        }
    }

    /// 知らせのあるファイルを位置 off から n バイト読んだ: 印をいまの数に (Linux の kernfs_seq_show の of->event)
    pub fn poll_read(&mut self, off: usize, n: usize) {
        if let Kind::Inode(ino, _) = &self.kind
            && let Some((ev, _)) = ino.poll_event()
            && ino.poll_seen(off, n)
        {
            self.seen_event = ev;
        }
    }

    /// マウントの表にいないファイルシステムのもの (パイプ、ソケット、名前のない inode) の、statfs の f_type。ほかは None
    pub fn own_fs(&self) -> Option<u64> {
        const PIPEFS: u64 = 0x5049_5045;
        const SOCKFS: u64 = 0x534f_434b;
        const PIDFS: u64 = 0x5049_4446;
        const ANON_INODE: u64 = 0x0904_1934;
        match &self.kind {
            _ if self.fifo.is_some() => None,
            Kind::PipeRead(_) | Kind::PipeWrite(_) | Kind::PipeRw(_) => Some(PIPEFS),
            Kind::PidFd(_) => Some(PIDFS),
            _ if self.anon() => Some(ANON_INODE),
            Kind::Ops(o) if o.stat().mode & S_IFMT == vfs::S_IFSOCK => Some(SOCKFS),
            _ => None,
        }
    }

    /// 名前のない inode のもの (Linux の anon_inode と pidfs: inotify、eventfd、timerfd、signalfd、epoll、fanotify、
    /// pidfd など。/proc/PID/fd が anon_inode:...)。属性は変えられない (anon_inode_setattr と pidfs_setattr が
    /// EOPNOTSUPP)
    pub fn anon(&self) -> bool {
        match &self.kind {
            Kind::PidFd(_) | Kind::Landlock(_) | Kind::SeccompNotify(_) => true,
            Kind::Ops(o) => o.describe().starts_with("anon_inode:"),
            _ => false,
        }
    }

    /// ファイルシステムの inode と開いたときのパス: Kind::Inode と、名前つきのパイプ (FIFO) を開いたもの (fifo)。
    /// fd で inode の属性を見る・変えるもの (fstatfs、fchmod、fchown、futimens、xattr、AT_EMPTY_PATH) はこれで
    pub fn node(&self) -> Option<(&InodeRef, &Spot)> {
        match (&self.kind, &self.fifo) {
            (Kind::Inode(i, p), _) | (_, Some((i, p))) => Some((i, p)),
            _ => None,
        }
    }

    /// 何を開いているか (/proc/PID/fd/N の readlink)
    pub fn describe(&self) -> String {
        if let Some((_, path)) = &self.fifo {
            return alloc::format!("/{}", path.name());
        }
        match &self.kind {
            Kind::Tty(t) => tty::name(t, false),
            Kind::PtyMaster(t) => tty::name(t, true),
            Kind::Null => "/dev/null".into(),
            Kind::Zero => "/dev/zero".into(),
            Kind::Random => "/dev/urandom".into(),
            // nsfs の口は "uts:[N]" (Linux の ns_dname)
            Kind::Inode(ino, path) if crate::ns::bare(ino, path.text()).is_some() => path.text().into(),
            Kind::Inode(_, path) => alloc::format!("/{}", path.name()),
            Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) => alloc::format!("pipe:[{}]", p.ino),
            Kind::Ops(o) => o.describe(),
            Kind::PidFd(_) => "anon_inode:[pidfd]".into(),
            Kind::SeccompNotify(_) => "anon_inode:seccomp notify".into(),
            Kind::Landlock(_) => "anon_inode:[landlock-ruleset]".into(),
        }
    }

    /// 読まれずに残っているもの (/proc/ai/fd): パイプと socketpair はバイト、TCP / UDP は届いている分、
    /// eventfd は数、inotify はバイト。ないもの (ふつうのファイルなど) は None
    pub fn pending(&self) -> Option<u64> {
        Some(match &self.kind {
            Kind::PipeRead(p) | Kind::PipeRw(p) => p.borrow().len() as u64,
            Kind::Ops(o) => return o.pending(),
            _ => return None,
        })
    }

    /// recvmmsg がとっておいたエラーがあれば POLLERR (Linux の sock_poll の sk_err)
    fn recv_err_mask(&self) -> u32 {
        if self.recv_err != 0 || self.send_err != 0 { POLLERR } else { 0 }
    }

    /// poll 用: (読める, 書ける, 閉じた/エラー)
    pub fn readiness(&self) -> (bool, bool, bool) {
        match &self.kind {
            Kind::Tty(t) => tty::readiness(t),
            Kind::PtyMaster(t) => tty::master_readiness(t),
            Kind::PipeRead(p) => {
                let p = p.borrow();
                (p.len() > 0 || p.writers == 0, false, p.writers == 0 && p.len() == 0)
            }
            Kind::PipeWrite(p) => {
                let p = p.borrow();
                (false, !p.full(), p.readers == 0)
            }
            Kind::PipeRw(p) => {
                let p = p.borrow();
                (p.len() > 0, !p.full(), false)
            }
            // ソケット (AF_UNIX、TCP / UDP) は poll のビットから
            Kind::Ops(o) if o.mask_readiness() => {
                let m = o.poll_mask().unwrap_or(0) | self.recv_err_mask();
                (m & (POLLIN | POLLHUP | POLLERR) != 0, m & POLLOUT != 0, m & (POLLHUP | POLLERR) != 0)
            }
            // 終わったら読める、片づけられたら POLLHUP も (PIDFD_THREAD のものは O_EXCL の印: そのスレッドを見る)
            Kind::PidFd(pid) => {
                let (exited, reaped) = proc::pidfd_state(*pid, self.flags & PIDFD_THREAD != 0);
                (exited, false, reaped)
            }
            Kind::Ops(o) => o.readiness(),
            Kind::SeccompNotify(l) => l.readiness(),
            _ => (true, true, false),
        }
    }

    pub fn poll_shown(&self) {
        match &self.kind {
            Kind::Ops(o) => o.poll_shown(),
            Kind::Inode(ino, _) => ino.tap().into_iter().for_each(|t| t.shown()),
            _ => {}
        }
    }

    /// poll のビット (Linux の f_op->poll と同じもの: POLLIN、POLLOUT、POLLERR、POLLHUP、POLLPRI、POLLRDHUP ...)。
    /// AF_UNIX のソケット、パイプ、いつでも読み書きできるもの (Linux の DEFAULT_POLLMASK) だけ。ほかは None
    /// (readiness の 3 つで)
    pub fn poll_mask(&self) -> Option<u32> {
        Some(match &self.kind {
            // ソケット (AF_UNIX、TCP / UDP: recvmmsg がとっておいたエラーも)
            Kind::Ops(o) if o.mask_readiness() => o.poll_mask().unwrap_or(0) | self.recv_err_mask(),
            // Linux の pipe_poll: 読む口は中身があれば IN、書く口がなければ HUP。書く口は箱があれば OUT、読む口が
            // なければ ERR
            Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) => {
                let p = p.borrow();
                let mut m = 0;
                if self.readable() {
                    if p.len() > 0 {
                        m |= POLLIN | POLLRDNORM;
                    }
                    if p.writers == 0 {
                        m |= POLLHUP;
                    }
                }
                if self.writable() {
                    if !p.full() {
                        m |= POLLOUT | POLLWRNORM;
                    }
                    if p.readers == 0 {
                        m |= POLLERR;
                    }
                }
                m
            }
            // 知らせのあるもの (cgroup のファイル): この口で読んでから知らせがあれば (開いたばかりも) PRI と ERR も
            // (Linux の kernfs_generic_poll)
            Kind::Inode(ino, _) => {
                let m = POLLIN | POLLOUT | POLLRDNORM | POLLWRNORM | ino.tap().map_or(0, |t| t.mask());
                match ino.poll_event() {
                    Some((ev, _)) if ev != self.seen_event => m | POLLPRI | POLLERR,
                    _ => m,
                }
            }
            Kind::Null | Kind::Zero | Kind::Random => POLLIN | POLLOUT | POLLRDNORM | POLLWRNORM,
            Kind::Ops(o) => return o.poll_mask(),
            _ => return None,
        })
    }

    /// poll をファイルシステムに聞くもの (FUSE のふつうのファイル: Inode::polls) の inode。聞くと眠るので、借りずに
    /// Inode::poll で
    pub fn fs_poll(&self) -> Option<InodeRef> {
        match &self.kind {
            Kind::Inode(i, _) if i.polls() => Some(i.clone()),
            _ => None,
        }
    }

    /// poll で待つときの印 (変わったときに poll_wake されるもの)。None はわからない (何かあれば起こす)
    /// 変わったら必ず poll_wake する (FileOps::poll_fixed)
    pub fn poll_fixed(&self) -> bool {
        match &self.kind {
            Kind::PipeRead(_) | Kind::PipeWrite(_) | Kind::PipeRw(_) => true,
            Kind::Ops(o) => o.poll_fixed(),
            _ => false,
        }
    }

    pub fn poll_keys(&self) -> Option<alloc::vec::Vec<usize>> {
        Some(match &self.kind {
            Kind::Tty(t) | Kind::PtyMaster(t) => alloc::vec![t.borrow().poll_key()],
            Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) => alloc::vec![Rc::as_ptr(p) as usize],
            // eventfd、inotify、ソケット (FileOps::poll_keys)。印がないと、どこかのパイプに書くたびに起こされる (Firefox の
            // gmain が 1 秒に何百回も起きていた)
            Kind::PidFd(_) => alloc::vec![proc::pidfd_key()],
            Kind::SeccompNotify(l) => alloc::vec![l.chan()],
            // 知らせのあるもの (cgroup のファイル) は、知らせたときに起こされる印
            Kind::Inode(ino, _) if ino.poll_event().is_some() => alloc::vec![ino.poll_event().unwrap().1],
            Kind::Inode(ino, _) if ino.tap().is_some() => alloc::vec![crate::psi::key()],
            // ファイルシステムに聞くもの (FUSE) は、サーバーが起こす印
            Kind::Inode(ino, _) if ino.poll_wakes().is_some() => alloc::vec![ino.poll_wakes().unwrap().0],
            // いつでも読み書きできる (待たない)
            Kind::Null | Kind::Zero | Kind::Random | Kind::Inode(..) => alloc::vec![],
            Kind::Ops(o) => return o.poll_keys(),
            _ => return None,
        })
    }
}

/// 開いたファイル f の位置を動かす (lseek)。getdents と同じく、開いたファイルは借りずに (前は、ディレクトリの statfs が NTFS の空きの表を読んで
/// 眠った)。位置はひとりずつ使う (Linux の fdget_pos)
pub fn lseek(f: &FileRef, off: i64, whence: u32) -> Result<usize, i64> {
    let _pos = pos_hold(f)?;
    let (kind, mut at) = match &*f.borrow() {
        b => (b.kind.clone(), b.offset),
    };
    let r = seek(&kind, &mut at, off, whence);
    f.borrow_mut().offset = at;
    r
}

/// lseek の中身: at はいまの位置で、動かしたら新しい位置に
fn seek(kind: &Kind, at: &mut usize, off: i64, whence: u32) -> Result<usize, i64> {
    // ディレクトリ: ext4 は htree のハッシュの位置なので終わりは i64::MAX (ext4_dir_llseek)、ほか (tmpfs) は
    // SEEK_SET と SEEK_CUR だけ (dcache_dir_lseek)
    if let Kind::Inode(ino, _) = kind
        && ino.meta().is_dir()
    {
        const EXT4_SUPER_MAGIC: u64 = 0xef53;
        // ディスクを待って眠るもの (NTFS、FAT、FUSE) は ext4 ではないので、聞かない (NTFS は空きの表をぜんぶ読む)
        let st = if ino.sleeps() { [0; 120] } else { ino.statfs() };
        let ext4 = u64::from_le_bytes(st[0..8].try_into().unwrap()) == EXT4_SUPER_MAGIC;
        // 消した (rmdir) ext4 のディレクトリは大きさ 0 のふつうのもの (ext4_rmdir が i_size を 0 にし、索引の
        // ないディレクトリとして ext4_llseek): 終わりは 0、位置は s_maxbytes まで。nullfs は . と .. の 2 つで、終わりも
        // 位置の終わりも 2 (nullfs_dir_llseek)
        let flat = if crate::nullfs::is(ino) {
            Some((2, 2))
        } else if ext4 && ino.meta().nlink == 0 {
            Some((u32::MAX as i64 * i64::from_le_bytes(st[8..16].try_into().unwrap()).max(1024), 0))
        } else {
            None
        };
        // Linux の generic_file_llseek_size
        if let Some((maxbytes, eof)) = flat {
            let new = match whence {
                0 => Some(off),
                1 if off == 0 => return Ok(*at),
                1 => (*at as i64).checked_add(off),
                2 => off.checked_add(eof),
                3 | 4 if off < 0 || off >= eof => return Err(-6),
                3 => Some(off),
                4 => Some(eof),
                _ => None,
            };
            let new = new.filter(|&n| n >= 0 && n <= maxbytes).ok_or_else(|| crate::why::inval())?;
            *at = new as usize;
            return Ok(*at);
        }
        let new = match whence {
            0 => Some(off),
            1 => (*at as i64).checked_add(off),
            2 if ext4 => i64::MAX.checked_add(off),
            // 終わり (i64::MAX) から先と負は ENXIO (generic_file_llseek_size は u64 にしてくらべる)
            3 if ext4 => return if off < 0 || off == i64::MAX { Err(-6) } else { *at = off as usize; Ok(*at) },
            4 if ext4 => return if off < 0 || off == i64::MAX { Err(-6) } else { *at = i64::MAX as usize; Ok(*at) },
            _ => None,
        };
        let new = new.filter(|&n| n >= 0).ok_or_else(|| crate::why::inval())?;
        *at = new as usize;
        return Ok(*at);
    }
    // /dev/null、zero、urandom、full は、いつも 0 (Linux の null_lseek と、位置の進まない noop_llseek)
    if matches!(kind, Kind::Null | Kind::Zero | Kind::Random) || matches!(kind, Kind::Ops(o) if o.noop_seek() && o.seekable()) {
        *at = 0;
        return Ok(0);
    }
    if let Kind::Ops(o) = kind
        && let Some(r) = o.llseek(off, whence)
    {
        return r;
    }
    if let Kind::Ops(o) = kind
        && o.noop_seek()
    {
        return Ok(*at);
    }
    let size = match kind {
        Kind::Inode(ino, _) => ino.meta().size as i64,
        Kind::Ops(o) => match o.size() {
            Some(s) => s,
            // 大きさのない位置のあるもの (usbfs) は SEEK_SET と SEEK_CUR だけ (Linux の usbdev_lseek)
            None if o.seekable() && whence <= 1 => 0,
            None if o.seekable() => return Err(crate::why::inval()),
            None => return Err(-ESPIPE),
        },
        _ => return Err(-ESPIPE),
    };
    const SEEK_DATA: u32 = 3;
    const SEEK_HOLE: u32 = 4;
    const ENXIO: i64 = 6;
    // 穴を知っているもの (ext4 の extent)
    if (whence == SEEK_DATA || whence == SEEK_HOLE)
        && off >= 0
        && off < size
        && let Kind::Inode(ino, _) = kind
        && let Some(r) = ino.seek_data(off as u64, whence == SEEK_HOLE)
    {
        *at = r? as usize;
        return Ok(*at);
    }
    let base = match whence {
        0 => 0,
        1 => *at as i64,
        2 => size,
        // 穴はないので、データは末尾まで続き、穴は末尾にだけある
        SEEK_DATA | SEEK_HOLE if off < 0 || off >= size => return Err(-ENXIO),
        SEEK_DATA => 0,
        SEEK_HOLE => return Ok({
            *at = size as usize;
            *at
        }),
        _ => return Err(crate::why::inval()),
    };
    // ファイルの大きさの上限 (s_maxbytes) まで (Linux の vfs_setpos。いまの位置を聞くだけならよい)
    let max = match kind {
        Kind::Inode(ino, _) => ino.max_bytes() as i64,
        _ => i64::MAX,
    };
    let new = base.checked_add(off).filter(|&n| n >= 0 && (n <= max || n == *at as i64)).ok_or_else(|| crate::why::inval())?;
    *at = new as usize;
    Ok(*at)
}

/// ディレクトリ f のつぎの項目を、linux_dirent64 で out に max バイトまで。offset は次に読む位置 (名前のハッシュか、並びの番号)。
/// 開いたファイルは借りずに: 一覧も .. も、ディスクを待って眠ることがある (NTFS、FAT、FUSE)。前は借りたまま眠ったので、そのあいだに
/// 同じ口を持つほかの人 (fork した子) が閉じるだけで、機械ごと panic した (test/badntfs.c の shared)。位置はひとりずつ使う
/// (Linux の fdget_pos)
pub fn getdents(f: &FileRef, out: &mut Vec<u8>, max: usize) -> Result<(), i64> {
    let _pos = pos_hold(f)?;
    let (dir, path, mut offset, old) = match &*f.borrow() {
        b => match &b.kind {
            Kind::Inode(dir, path) if dir.meta().is_dir() => (dir.clone(), path.here().into_owned(), b.offset, b.dirents.clone()),
            _ => return Err(-ENOTDIR),
        },
    };
    // 自分で答えるもの (FUSE の READDIR)
    if let Some(r) = dir.getdents(offset as u64, max, out) {
        f.borrow_mut().offset = r? as usize;
        return Ok(());
    }
    // 開いたまま消された (rmdir) ディレクトリは ENOENT (Linux の iterate_dir の IS_DEADDIR)
    if dir.meta().nlink == 0 {
        return Err(-vfs::ENOENT);
    }
    // 位置から読めるものは、全部をコピーせずに
    if let Some(r) = getdents_stream(&dir, &path, &mut offset, out, max) {
        f.borrow_mut().offset = offset;
        return r;
    }
    let list = match old {
        Some(l) if offset != 0 => l,
        _ => {
            let up = vfs::dotdot(&path, &dir);
            let dot = |name: &str, i: &InodeRef| vfs::DirEntry { name: String::from(name), ino: i.meta().ino, mode: vfs::S_IFDIR };
            let mut list = dir.readdir()?;
            list.splice(0..0, [dot(".", &dir), dot("..", &up)]);
            let list = Rc::new(list);
            f.borrow_mut().dirents = Some(list.clone());
            list
        }
    };
    let mut full = false;
    while let Some(e) = list.get(offset) {
        full = !put_dirent(out, max, e.ino, &e.name, e.mode, offset as u64 + 1);
        if full {
            break;
        }
        offset += 1;
    }
    f.borrow_mut().offset = offset;
    if full && out.is_empty() { Err(crate::why::inval()) } else { Ok(()) }
}

/// getdents の、位置から読めるもの (tmpfs、proc、ext4)。ほかは None。offset は進める
fn getdents_stream(dir: &InodeRef, path: &str, offset: &mut usize, out: &mut Vec<u8>, max: usize) -> Option<Result<(), i64>> {
    // 使えるか (終わりの位置で読んでみる)。hashed は . と .. もふくむ
    let (hashed, end) = match dir.readdir_offsets(crate::tmpfs::DIR_OFFSET_EOD, &mut |_, _, _, _| false) {
        Some(_) => (false, crate::tmpfs::DIR_OFFSET_EOD),
        None => {
            let _ = dir.readdir_hashed(i64::MAX as u64, &mut |_, _, _, _| false)?;
            (true, i64::MAX as u64)
        }
    };
    // Linux の filldir64 と同じく、項目の d_off は次の項目の位置 (入れるときに前のものを書きかえる)、最後の
    // ものは読み終えたときの位置
    let mut prev: Option<usize> = None;
    let mut put = |out: &mut Vec<u8>, ino: u64, name: &str, mode: u32, pos: u64| -> bool {
        let start = out.len();
        if !put_dirent(out, max, ino, name, mode, 0) {
            return false;
        }
        if let Some(p) = prev.replace(start) {
            out[p + 8..p + 16].copy_from_slice(&(pos as i64).to_le_bytes());
        }
        true
    };
    // . が位置 0、.. が 1 (dir_emit_dots)。名前はそれぞれの offset、読み終えたら end
    let mut pos = *offset as u64;
    let mut full = false;
    if pos == 0 && !hashed {
        full = !put(out, dir.meta().ino, ".", vfs::S_IFDIR, 0);
        if !full {
            pos = 1;
        }
    }
    if pos == 1 && !full && !hashed {
        let parent = vfs::dotdot(path, dir);
        full = !put(out, parent.meta().ino, "..", vfs::S_IFDIR, 1);
        if !full {
            pos = 2;
        }
    }
    // 終わりの位置かその先 (lseek で) は読まない (Linux の offset_readdir: ctx->pos < DIR_OFFSET_EOD のときだけ)
    if !full && pos < end {
        let (start, before) = (pos, out.len());
        let mut give = |off: u64, name: &str, ino: u64, mode: u32| {
            pos = off;
            full = !put(out, ino, name, mode, off);
            !full
        };
        let r = if hashed { dir.readdir_hashed(start, &mut give) } else { dir.readdir_offsets(start, &mut give) };
        match r? {
            Ok(()) if !full => pos = end,
            Ok(()) => {}
            // 読めたところまでは渡す (Linux の getdents64)。しくじりは、つぎの呼び出しで
            Err(_) if out.len() != before => pos += 1,
            Err(e) => return Some(Err(e)),
        }
    }
    if let Some(p) = prev {
        out[p + 8..p + 16].copy_from_slice(&(pos as i64).to_le_bytes());
    }
    *offset = pos as usize;
    // 1 つも入らなかった: 次の項目がバッファより大きい
    if out.is_empty() && full {
        return Some(Err(crate::why::inval()));
    }
    Some(Ok(()))
}

/// linux_dirent64 を 1 つ、out の終わりに (next は次の項目の位置)。max バイトに入らなければ false
fn put_dirent(out: &mut Vec<u8>, max: usize, ino: u64, name: &str, mode: u32, next: u64) -> bool {
    let (start, reclen) = (out.len(), (19 + name.len() + 1 + 7) & !7);
    if start + reclen > max {
        return false;
    }
    out.extend_from_slice(&ino.to_le_bytes());
    out.extend_from_slice(&next.to_le_bytes());
    out.extend_from_slice(&(reclen as u16).to_le_bytes());
    out.push(dtype(mode));
    out.extend_from_slice(name.as_bytes());
    out.resize(start + reclen, 0);
    true
}

// [lockless]
fn dtype(mode: u32) -> u8 {
    match mode & S_IFMT {
        0o010000 => 1,  // DT_FIFO
        0o020000 => 2,  // DT_CHR
        0o040000 => 4,  // DT_DIR
        0o060000 => 6,  // DT_BLK
        0o100000 => 8,  // DT_REG
        0o120000 => 10, // DT_LNK
        0o140000 => 12, // DT_SOCK
        _ => 0,
    }
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        tally(-1);
        use core::sync::atomic::Ordering::Relaxed;
        // 大きなロックなしで落とすとき (fast_drop) は、リースも見張りもないのを先に見た。そのあと置かれたものは、このファイルの
        // ものではない (表にもうない) ので見ない: 見ると、大きなロックなしで、その表をさわる
        let alone = crate::smp::holding();
        // flock のロックと OFD ロック、リースは OpenFile ごと (その場所で見分ける): 最後の参照が閉じたら外す
        if self.locked || alone && LEASES.load(Relaxed) != 0 {
            locks().release_file(self);
        }
        // (表の弱い参照があるので、大きなロックなしでは落とさない)
        if alone && (self.flags & crate::fasync::FASYNC != 0 || self.fown.is_some()) {
            crate::fasync::closed(self);
        }
        // 名前つきのパイプ (FIFO) を閉じた (Linux の __fput の fsnotify_close: f_op->release の前)
        if let Some((ino, path)) = &self.fifo
            && !self.nonotify
        {
            use crate::vfs::notify::{IN_CLOSE_NOWRITE, IN_CLOSE_WRITE};
            let ev = if self.writable() { IN_CLOSE_WRITE } else { IN_CLOSE_NOWRITE };
            crate::vfs::notify::file_event(&path.here(), ino, ev);
        }
        if let Some((ino, _)) = &self.fifo {
            crate::vfs::notify::node_closed(ino);
        }
        match &self.kind {
            Kind::Ops(o) => o.release(),
            Kind::PidFd(pid) => {
                if self.flags & PIDFD_AUTOKILL != 0 {
                    let info = crate::signal::SigInfo::from(crate::signal::SI_KERNEL);
                    let _ = crate::signal::send_group(*pid, crate::signal::SIGKILL, info);
                }
                crate::pidfd::closed(*pid);
            }
            Kind::Inode(ino, path) => {
                if alone && !self.nonotify && OPEN_WATCHED.load(Relaxed) != 0 {
                    let ev = if self.writable() { crate::vfs::notify::IN_CLOSE_WRITE } else { crate::vfs::notify::IN_CLOSE_NOWRITE };
                    crate::vfs::notify::file_event(&path.here(), ino, ev);
                }
                crate::vfs::notify::node_closed(ino);
                ino.released();
            }
            Kind::PipeRead(p) => {
                { let mut pp = p.borrow_mut(); pp.readers -= 1; pp.generation += 1; }
                proc::wakeup(Rc::as_ptr(p) as usize);
                proc::poll_wake(Rc::as_ptr(p) as usize);
                pipe_released(p);
            }
            Kind::PipeWrite(p) => {
                { let mut pp = p.borrow_mut(); pp.writers -= 1; pp.generation += 1; }
                proc::wakeup(Rc::as_ptr(p) as usize);
                proc::poll_wake(Rc::as_ptr(p) as usize);
                pipe_released(p);
            }
            Kind::PipeRw(p) => {
                let mut pp = p.borrow_mut();
                pp.readers -= 1;
                pp.writers -= 1;
                pp.generation += 1;
                drop(pp);
                proc::wakeup(Rc::as_ptr(p) as usize);
                proc::poll_wake(Rc::as_ptr(p) as usize);
                pipe_released(p);
            }
            Kind::Tty(t) if matches!(t.borrow().dev, tty::Dev::Pty(_)) => tty::close_slave(t),
            Kind::PtyMaster(t) => tty::close_master(t),
            _ => {}
        }
    }
}

/// パイプの口を閉じた: 読む口か書く口の最後のもので、もう片方は残っているなら、両方の O_ASYNC の表に知らせる
/// (Linux の pipe_release。閉じた口はもう表にいない)
fn pipe_released(p: &Rc<PipeCell>) {
    let (fa, last) = {
        let pp = p.borrow();
        (pp.fasync, (pp.readers == 0) != (pp.writers == 0))
    };
    if fa && last {
        crate::fasync::pipe_readers(p);
        crate::fasync::pipe_writers(p);
    }
}

/// パイプの大きさ (Linux と同じ既定値と、ふつうの人が F_SETPIPE_SZ で広げられる上限 fs.pipe-max-size)
pub const PIPE_SIZE: usize = 64 * 1024;
pub static PIPE_MAX: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(1024 * 1024);
/// ふつうの人が持っているパイプのページがこれをこえると、新しいパイプは 2 ページだけ (fs.pipe-user-pages-soft)。0 は限りなし
pub static PIPE_SOFT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(16384);

/// 頼まれたパイプの大きさを 2 の累乗のページに (Linux の round_pipe_size)。2 GiB をこえれば EINVAL
pub fn round_pipe(n: u32) -> Result<usize, i64> {
    if n > 1 << 31 { Err(crate::why::inval()) } else { Ok((n as usize).max(PGSIZE).next_power_of_two()) }
}

/// 大きなロックなしの read/write (Pipe::fast_rw) の数: [0] はうまくいったもの、ほかはふつうの道へ行ったわけ
/// (2 大きさ、3 fd の表をほかのスレッドが変えている途中、4 パイプでない、5 6 ... は fast_rw_inner を見よ)。7 は、うまくいった
/// もののうち空のパイプで終わり (0) か EAGAIN を返したもの。13 は名前つきのパイプ (FIFO)。/proc/bkl に出す
pub static FAST_RW: crate::cell::Tally<14> = crate::cell::Tally::new();
/// 大きなロックなしのファイルの read (fast_read_file) の数: [0] うまくいったもの、ほかはふつうの道へ行ったわけ
/// (1 大きさか、わざとしくじらせる決まりがある、2 IN_ACCESS の見張り、3 fd の表をほかのスレッドが変えている途中、4 ほかの人がその開いたファイルの
/// 位置を使っている途中 (pos_slow)、5 ext4 のファイルでない、6 ページキャッシュにない、7 atime を変えるかもしれない
/// (vfs::atime_fresh))。/proc/bkl に出す
pub static FAST_READ: crate::cell::Tally<8> = crate::cell::Tally::new();

/// 新しいパイプの大きさ (Linux の alloc_pipe_info: pipe-max-size のほうが小さければ、それ)
fn pipe_size() -> usize {
    let max = PIPE_MAX.load(core::sync::atomic::Ordering::Relaxed);
    if PIPE_SIZE > max && !crate::cred::current().capable(crate::cred::CAP_SYS_RESOURCE) { max } else { PIPE_SIZE }
}

/// パイプの中身: Linux の pipe_buffer と同じく、ページ (4KiB) ひとつずつの箱の列。箱の数はパイプの大きさ / 4KiB
/// まで (Linux の max_usage。POLLOUT は箱があいていること)。write は、書く長さの 4KiB の端数が前の箱にまるごと
/// 入るときだけそこへ足し (merge)、ほかは新しい箱へ (anon_pipe_write)。なので 4KiB (PIPE_BUF) までの write は
/// 分かれない。splice で入れたもの (ファイルのページのかけら) は足さない箱。読みきった箱はすぐ捨てる (pipe_read)。
/// O_DIRECT の口で書いた箱は小包 (PACKET): read はそこで終わり、入りきらない残りは捨てる
pub struct PageQueue {
    /// (ページ, 読むところ, 書いたところ, 箱の印: MERGE か PACKET)
    pub pages: alloc::collections::VecDeque<(*mut u8, usize, usize, u8)>,
    pub len: usize,
    /// 読みきった箱のページを 1 つとっておき、次の箱に使う (Linux の pipe->tmp_page。小さな write と read を
    /// くりかえすたびに、ページをとって返さないように)
    pub spare: Option<*mut u8>,
}

/// 箱の印: 次の write の端数を足してよい (Linux の PIPE_BUF_FLAG_CAN_MERGE)
pub const MERGE: u8 = 1;
/// 箱の印: 小包 (Linux の PIPE_BUF_FLAG_PACKET)
pub const PACKET: u8 = 2;

impl PageQueue {
    const fn new() -> Self {
        PageQueue { pages: alloc::collections::VecDeque::new(), len: 0, spare: None }
    }

    /// 新しい箱のページ (書いたところしか読まないので、0 にしなくてよい)
    // [lockless]
    pub fn page(&mut self) -> Option<*mut u8> {
        self.spare.take().or_else(|| {
            let p = crate::kalloc::alloc_dirty()?;
            // 書いた人の箱のもの (Linux の __GFP_ACCOUNT)
            crate::memcg::charge(p, crate::memcg::KPAGE, crate::memcg::Limit::None);
            Some(p)
        })
    }

    /// 読みきった箱のページを返す
    fn release(&mut self, p: *mut u8) {
        if self.spare.is_none() {
            self.spare = Some(p);
        } else {
            crate::kalloc::free(p);
        }
    }

    /// 箱が slots こまでのパイプに n バイトを write したら、いま入るバイト数。merge は前の箱に足してよいか
    /// (write の初めだけ)
    // [lockless]
    fn write_room(&self, n: usize, slots: usize, merge: bool) -> usize {
        let free = slots.saturating_sub(self.pages.len());
        let chars = n % PGSIZE;
        let merged = if merge && chars != 0 && self.pages.back().is_some_and(|b| b.3 & MERGE != 0 && b.2 + chars <= PGSIZE) { chars } else { 0 };
        merged + (n - merged).min(free * PGSIZE)
    }

    /// write の 1 回分: 入るだけ入れて (write_room と同じだけ)、入れたバイト数。ページがとれなければ、何も入れて
    /// いなければ ENOMEM。packet なら、新しい箱は小包 (前の箱に足せるときは足す: Linux の anon_pipe_write も)
    // [lockless]
    fn push_write(&mut self, src: &[u8], slots: usize, merge: bool, packet: bool) -> Result<usize, i64> {
        let mut done = 0;
        let chars = src.len() % PGSIZE;
        if merge
            && chars != 0
            && let Some(b) = self.pages.back_mut()
            && b.3 & MERGE != 0
            && b.2 + chars <= PGSIZE
        {
            unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), b.0.add(b.2), chars) };
            b.2 += chars;
            done = chars;
        }
        while done < src.len() && self.pages.len() < slots {
            let Some(p) = self.page() else {
                if done == 0 {
                    return Err(-12); // ENOMEM
                }
                break;
            };
            let k = PGSIZE.min(src.len() - done);
            unsafe { core::ptr::copy_nonoverlapping(src[done..].as_ptr(), p, k) };
            self.pages.push_back((p, 0, k, if packet { PACKET } else { MERGE }));
            done += k;
        }
        self.len += done;
        Ok(done)
    }

    /// max バイトの read 1 回で (渡すバイト数, 取り除くバイト数)。小包のところで終わり、その残りも取り除く (Linux の
    /// anon_pipe_read)
    // [lockless]
    fn span(&self, max: usize) -> (usize, usize) {
        let (mut n, mut gone) = (0, 0);
        for &(_, r, w, f) in &self.pages {
            if n >= max {
                break;
            }
            let k = (w - r).min(max - n);
            n += k;
            if f & PACKET != 0 {
                gone += w - r;
                break;
            }
            gone += k;
        }
        (n, gone)
    }

    /// 先頭から n バイトを捨てる (pop で写したあと)
    pub fn skip(&mut self, mut n: usize) {
        n = n.min(self.len);
        self.len -= n;
        while n > 0 {
            let (p, r, w, _) = self.pages[0];
            let k = (w - r).min(n);
            self.pages[0].1 += k;
            n -= k;
            if r + k == w {
                self.release(p);
                self.pages.pop_front();
            }
        }
    }

    /// 先頭から、小包かどうかを見ずに読む。consume なら取り除く
    pub fn pop(&mut self, dst: &mut [u8], consume: bool) -> usize {
        let mut done = 0;
        let mut i = 0;
        while done < dst.len() && i < self.pages.len() {
            let (p, r, w, _) = self.pages[i];
            let k = (w - r).min(dst.len() - done);
            unsafe { core::ptr::copy_nonoverlapping(p.add(r), dst[done..].as_mut_ptr(), k) };
            done += k;
            if consume {
                self.pages[i].1 += k;
                if r + k == w {
                    self.release(p);
                    self.pages.pop_front();
                    continue;
                }
            }
            i += 1;
        }
        if consume {
            self.len -= done;
        }
        done
    }
}

impl Drop for PageQueue {
    fn drop(&mut self) {
        for (p, _, _, _) in self.pages.drain(..) {
            crate::kalloc::free(p);
        }
        if let Some(p) = self.spare.take() {
            crate::kalloc::free(p);
        }
    }
}

pub struct Pipe {
    pub data: PageQueue,
    pub cap: usize,
    /// 作った人の、パイプのページの数 (cap のぶん)
    count: crate::ns::Count,
    pub readers: usize,
    pub writers: usize,
    /// FIFO が読み/書きで開かれた回数 (相手がすぐ閉じても、来たことはわかる)
    r_opened: u64,
    w_opened: u64,
    /// 書かれたり口が閉じたりするたびに増える (epoll の EPOLLET が「新しいこと」を見分ける)
    pub generation: u64,
    /// これまでに書かれた / 読まれたバイト数 (SCM_RIGHTS の fd がどのバイトについてきたか)
    pub wrote: u64,
    pub taken: u64,
    /// このパイプで眠っているもの (読む・書く・FIFO を開く) の数。大きなロックなしの read/write (fast_rw) は、
    /// 0 でなければ起こしを頼む
    pub sleepers: usize,
    /// poll / select で、いま待っている (待つかもしれない) 数 (PollWatch)。0 でなければ fast_rw は起こしを頼む
    pub watchers: usize,
    /// epoll に登録されたことがある (いつ待たれるかわからないので、fast_rw はいつも起こしを頼む)
    pub epolled: bool,
    /// O_ASYNC の口がある (fasync.rs の表にいる): 読み書きのたびに知らせるので、fast_rw は使わない
    pub fasync: bool,
    /// 中身を取り除く前に写して、眠りながら書いている人がいる (splice.rs の Taking): ほかの読む人は、終わるまで待つ
    /// (Linux は pipe->mutex を持ったまま書く。書く人は終わりに足すだけなので待たない)
    pub taking: bool,
    /// 小包の箱が入ることがある (O_DIRECT の口があった)。もどさない
    pub packets: bool,
}

/// 大きなロックなしの read (syscall::fast): ext4 のふつうのファイルで、読むところがページキャッシュに全部あるとき。
/// fd の表をほかのスレッドと、開いたファイル (オフセット) をほかの fd やプロセスと分けていない、
/// IN_ACCESS を待つ inotify の見張りがない、ときだけ。ほかは None でふつうの道へ
// [lockless]
pub fn fast_read_file(me: &proc::Proc, fd: u64, va: usize, len: usize) -> Option<i64> {
    let r = fast_read_file_inner(me, fd, va, len);
    FAST_READ.count(r.err().unwrap_or(0));
    r.ok()
}

/// 大きなロックなしの lseek (syscall::fast): ページキャッシュを通るファイル (ext4、tmpfs) の SEEK_SET、SEEK_CUR と、
/// 大きさをページキャッシュが知っているときの SEEK_END。fd の表と開いたファイルをだれとも分けていないときだけ
/// (fast_read_file と同じ。Linux も分けていなければ f_pos_lock を取らない)。位置だけを変えるので、ディレクトリでも同じ
/// (消した ext4 のディレクトリは s_maxbytes までなので、4 TiB より先はふつうの道で)。ほかは None でふつうの道へ
// [lockless]
pub fn fast_lseek(me: &proc::Proc, fd: u64, off: i64, whence: u64) -> Option<i64> {
    let files = me.files.as_ref()?;
    if !files.private() {
        return None;
    }
    let f = files.get().get(fd)?;
    if Rc::strong_count(f) != 1 {
        return None;
    }
    // ほかのプロセスが pidfd_getfd で写したばかりかもしれない: 位置の札を持って
    let _pos = pos_fast(f)?;
    let of = unsafe { &mut *f.as_ptr() };
    let Kind::Inode(ino, _) = &of.kind else { return None };
    let cached = ino.page_cacheable();
    if of.flags & O_PATH != 0 || !cached && !ino.fast_stat() {
        return None;
    }
    let base = match whence {
        0 => 0,
        1 => of.offset as i64,
        2 if cached => crate::vm::cached_size(ino.id())? as i64,
        2 => ino.peek_meta().filter(|m| m.mode & S_IFMT == vfs::S_IFREG)?.size as i64,
        _ => return None,
    };
    let new = base.checked_add(off).filter(|&n| (0..1 << 42).contains(&n))?;
    of.offset = new as usize;
    Some(new)
}

/// 大きなロックなしの fcntl の F_GETFD、F_SETFD、F_GETFL (syscall::fast。Rust の std は開くたびに F_SETFD を呼ぶ):
/// fd の表の印 (FD_CLOEXEC) と、開いたファイルの口を見るだけ (Linux も files->file_lock と、ロックなしの f_flags)。
/// ほかのスレッドと表を分けていれば門を通る (見ているあいだ、ふつうの道は fd を閉じたり置きかえたりしない)。F_GETFL は
/// ファイル (Kind::Inode) だけ (ソケットなどの O_LARGEFILE は FileOps に聞くので、ふつうの道で)。開いていない fd、ほかの
/// cmd はふつうの道へ
// [lockless]
pub fn fast_fcntl(me: &proc::Proc, fd: u64, cmd: u64, arg: u64) -> Option<i64> {
    const F_GETFD: u64 = 1;
    const F_SETFD: u64 = 2;
    const F_GETFL: u64 = 3;
    const FD_CLOEXEC: u64 = 1;
    use abi::O_LARGEFILE;
    if !matches!(cmd, F_GETFD | F_SETFD | F_GETFL) || crate::debug::FAIL_ON.load(core::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let files = me.files.as_ref()?;
    let _gate = if files.private() { None } else { Some(files.get().gate.read()?) };
    let slot = files.get().fds.get_mut(fd as usize)?.as_mut()?;
    match cmd {
        F_GETFD => Some(if slot.cloexec { FD_CLOEXEC as i64 } else { 0 }),
        F_SETFD => {
            slot.cloexec = arg & FD_CLOEXEC != 0;
            Some(0)
        }
        _ => {
            // 借りずに (ほかのプロセスと分けている OpenFile かもしれない。口の印を読むだけ)
            let of = unsafe { &*slot.file.as_ptr() };
            if !matches!(of.kind, Kind::Inode(..)) || of.flags & O_PATH != 0 {
                return None;
            }
            Some((of.flags | O_LARGEFILE) as i64)
        }
    }
}

/// 大きなロックなしの getcwd (syscall::fast): "/" と fd の表の cwd と NUL を写す (表をほかのスレッドと分けていれば門の
/// 中で読む: chdir は門を通して変える)。chroot の中 (ルートからのパスに読みかえる)、入れ物が小さい (ERANGE)、写せない
/// ページはふつうの道へ
// [lockless]
pub fn fast_getcwd(me: &proc::Proc, buf: usize, len: usize) -> Option<i64> {
    let files = me.files.as_ref()?;
    let _gate = if files.private() { None } else { Some(files.get().gate.read()?) };
    let t = files.get();
    // chroot の中と、たしかめてからディレクトリが消えたときは大きなロックの道で (sysfile::getcwd)
    // (名前で見えないディレクトリ (home.rs) も)
    if !t.at_root() || t.cwd_seen.get() != crate::vfs::dirs_gone() || !t.cwd_spot().clear(crate::vfs::mnt_tag(me), crate::vfs::dirs_ver()) {
        return None;
    }
    let cwd = t.cwd_spot().text().as_bytes();
    let n = cwd.len() + 2;
    if n > len {
        return None;
    }
    let pt = me.pt();
    (pt.copy_out_nofault(buf, b"/") && pt.copy_out_nofault(buf + 1, cwd) && pt.copy_out_nofault(buf + 1 + cwd.len(), &[0])).then_some(n as i64)
}

/// 開いていない fd の close (EBADF) を大きなロックなしで: fd の表をだれとも分けていないときだけ見る
// [lockless]
pub fn fast_close_badf(me: &proc::Proc, fd: u64) -> bool {
    me.files.as_ref().is_some_and(|files| files.private() && files.get().get(fd).is_none())
}

/// 大きなロックなしのソケット (AF_UNIX) の read / write (syscall::fast。unix.rs の fast_rw)
#[inline]
// [lockless]
pub fn fast_rw_sock(me: &proc::Proc, fd: u64, va: usize, len: usize, write: bool) -> Option<i64> {
    FAST_RW_SOCK.val()?(me, fd, va, len, write)
}

/// 大きなロックなしの /dev/null・/dev/zero の read / write (syscall::fast)。書くものは捨てるだけ (ユーザーのメモリも読まない。
/// Linux と同じ)、/dev/null は読むと 0、/dev/zero は 0 で埋める。入れ物がユーザーの番地からはみ出せば、ふつうの道で EFAULT
/// (access_ok)。開いたファイルの種類と読み書きの口はあとで変わらないので、借りずに見る
// [lockless]
pub fn fast_dev(me: &proc::Proc, fd: u64, va: usize, len: usize, write: bool) -> Option<i64> {
    let files = me.files.as_ref()?;
    let _gate = if files.private() { None } else { Some(files.get().gate.read()?) };
    let f = files.get().get(fd)?;
    let of = unsafe { &*f.as_ptr() };
    if !matches!(of.kind, Kind::Null | Kind::Zero) || va.checked_add(len).is_none_or(|e| e > crate::vm::MAXVA) {
        return None;
    }
    if write {
        // 書けない口なら EBADF をふつうの道で
        return of.writable().then_some(len.min(crate::sysfile::MAX_RW_COUNT) as i64);
    }
    if !of.readable() {
        return None;
    }
    match of.kind {
        Kind::Null => Some(0),
        Kind::Zero if len <= 64 * 1024 => {
            const Z: [u8; 4096] = [0; 4096];
            let mut done = 0;
            while done < len {
                let n = (len - done).min(Z.len());
                // 写っていないページがあれば、ふつうの道でやりなおす (そこまで書いた 0 はそのままでよい)
                if !me.pt().copy_out_nofault(va + done, &Z[..n]) {
                    return None;
                }
                done += n;
            }
            Some(len as i64)
        }
        _ => None,
    }
}

/// いまメモリにある中身を、ユーザーの va へ (ページキャッシュから。tmpfs は自分のページから)。写せなければ None
// [lockless]
fn read_now(me: &proc::Proc, ino: &InodeRef, off: usize, va: usize, len: usize) -> Option<usize> {
    if ino.page_cacheable() {
        return crate::vm::read_fast(me.pt(), ino.id(), off, va, len);
    }
    // 終わりの先は 0 だが、番地がユーザーのものでないか、位置と長さがあふれていれば、しくじり (ふつうの道が答える)
    if off.saturating_add(len) > i64::MAX as usize {
        return None;
    }
    crate::sysfile::access_ok(va, len).ok()?;
    ino.fast_read(me.pt(), off, va, len)
}

/// fast_read_file の中身。Err はふつうの道へ行ったわけ (FAST_READ の番号)
// [lockless]
fn fast_read_file_inner(me: &proc::Proc, fd: u64, va: usize, len: usize) -> Result<i64, usize> {
    const MAX: usize = 256 * 1024;
    // わざとしくじらせる決まり (fail.rs) があるあいだは通らない (ふつうの道で決まりが効くように)
    if len == 0 || len > MAX || crate::debug::FAIL_ON.load(core::sync::atomic::Ordering::Relaxed) {
        return Err(1);
    }
    if crate::vfs::notify::ACCESS_WATCHED.load(core::sync::atomic::Ordering::Relaxed) != 0 {
        return Err(2);
    }
    let files = me.files.as_ref().ok_or(3usize)?;
    // ほかのスレッドと分けている表は門を通って見る (見ているあいだ、fd は閉じられず、表も動かない)
    let _gate = if files.private() { None } else { Some(files.get().gate.read().ok_or(3usize)?) };
    let f = files.get().get(fd).ok_or(5usize)?;
    // 開いたファイルの位置の札 (Linux の f_pos_lock): ほかの CPU がこの開いたファイルの位置を使っている途中
    // (ほかのスレッドや、fork で分けたプロセスの read、lseek など) ならふつうの道へ
    let _pos = pos_fast(f).ok_or(4usize)?;
    // ほかのプロセスが大きなロックの中で借りているかもしれないので、借りずに見る (位置は札を持つ人だけが使う)
    let of = unsafe { &mut *f.as_ptr() };
    if !of.readable() {
        return Err(5);
    }
    let Kind::Inode(ino, _) = &of.kind else { return Err(5) };
    if !ino.page_cacheable() && !ino.fast_stat() {
        return Err(5);
    }
    // 読むと atime を変えるかもしれなければ、ふつうの道 (file_accessed) へ
    if !crate::vfs::atime_fresh(ino, of.flags) {
        return Err(7);
    }
    let n = read_now(me, ino, of.offset, va, len).ok_or(6usize)?;
    of.offset += n;
    Ok(n as i64)
}

/// 開いたファイルの位置 (offset) の札 (Linux の f_pos_lock と fdget_pos)。開いたファイルの場所のハッシュで選ぶ。
/// 大きなロックなしの read (fast_read_file) は fast を取ってから slow を見て、0 でなければやめる (ふつうの道へ)。
/// 位置を使うシステムコール (syscall::dispatch の pos_guard: read、write、lseek、getdents64 など) は、ふつうの
/// ファイルとディレクトリなら slow を増やしてから fast が空くのを待つ (大きなロックなしの read は眠らず、すぐ終わる)。
/// どちらかがかならず相手に気づくので (proc::Gate と同じ形)、同じ開いたファイルの位置を 2 人が同時に進めない。
/// ふつうの道どうしは大きなロックと read_inode_file の reading で順に。ハッシュがぶつかれば、ふつうの道へ行くだけ
#[repr(align(64))]
struct PosSlot {
    fast: core::sync::atomic::AtomicBool,
    slow: core::sync::atomic::AtomicU32,
}

static POS: [PosSlot; 64] = [const { PosSlot { fast: core::sync::atomic::AtomicBool::new(false), slow: core::sync::atomic::AtomicU32::new(0) } }; 64];

// [lockless]
fn pos_slot(f: &FileRef) -> &'static PosSlot {
    let a = Rc::as_ptr(f) as usize;
    &POS[((a >> 6) ^ (a >> 12)) % POS.len()]
}

/// 位置を使うシステムコールのあいだ (落とすと slow を戻す)
pub struct PosSlow(&'static PosSlot);

impl Drop for PosSlow {
    fn drop(&mut self) {
        self.0.slow.fetch_sub(1, core::sync::atomic::Ordering::SeqCst);
    }
}

/// 位置を使うシステムコール (大きなロックの中) のはじめに: 終わるまで、大きなロックなしの read にこの開いたファイルを
/// 読ませない
pub fn pos_slow(f: &FileRef) -> PosSlow {
    use core::sync::atomic::{Ordering::SeqCst, fence};
    let s = pos_slot(f);
    s.slow.fetch_add(1, SeqCst);
    fence(SeqCst);
    let mut w = crate::lastwords::Wait::new();
    while s.fast.load(SeqCst) {
        w.spin();
    }
    PosSlow(s)
}

/// 大きなロックなしの read が位置を使っているあいだ (落とすと fast を戻す)
pub struct PosFast(&'static PosSlot);

impl Drop for PosFast {
    // [lockless]
    fn drop(&mut self) {
        self.0.fast.store(false, core::sync::atomic::Ordering::Release);
    }
}

/// 大きなロックなしの道 (read、splice、lseek、write) が開いたファイルの位置を使う前に。取れなければ None (ふつうの道へ)
// [lockless]
pub fn pos_fast(f: &FileRef) -> Option<PosFast> {
    use core::sync::atomic::{Ordering::{Relaxed, Release, SeqCst}, fence};
    let s = pos_slot(f);
    // ほかの大きなロックなしの道が持っているなら、少し待つ (すぐ終わる。ふつうの道へ行くと、そのあいだほかの人も
    // みなふつうの道へ行き、行列になる)。ふつうの道が持っていれば待たない (眠るかもしれない)
    let mut spins = 0;
    while s.fast.compare_exchange_weak(false, true, SeqCst, Relaxed).is_err() {
        spins += 1;
        if spins > 4096 || s.slow.load(Relaxed) != 0 {
            return None;
        }
        core::hint::spin_loop();
    }
    fence(SeqCst);
    if s.slow.load(SeqCst) != 0 {
        s.fast.store(false, Release);
        return None;
    }
    Some(PosFast(s))
}

/// 大きなロックなしの getdents64 の数: [0] 答えた、ふつうの道へ: [1] 口の形 (O_PATH、ルートの ext4 でない、IN_ACCESS の
/// 見張り、fail)、[2] ext4 が読めない (ハッシュの順に読まない、キャッシュにない、消した、ディレクトリでない)、[3] 位置を
/// 使っている途中、[4] はじめの項目が入らない (EINVAL) かユーザーのページが写っていない、[5] atime を変えるかもしれない
/// (vfs::atime_fresh)。/proc/bkl に出す
pub static FAST_DENTS: crate::cell::Tally<6> = crate::cell::Tally::new();

/// getdents64 が 1 回に返すバイトの上限: 名前がいくつあっても、1 回の呼び出しは短く (前は入れ物の大きさだけ読み、10 万の名前を 16 MiB の
/// 入れ物で並べるあいだ、割り込みを止めて、ファイルシステムのロックを持っていた)。読む側はどれも、0 が返るまでくり返す
pub const DENTS_MAX: usize = 32 * 1024;

/// 大きなロックなしの getdents64 (syscall::fast): ext4 と tmpfs のディレクトリを、ふつうの道 (OpenFile::getdents) と
/// 同じ位置と並び (ext4 はハッシュの順、tmpfs は新しい順。d_off は次の項目の位置、終わりは FastFs::dir_end) で。開いた口の位置の札を取って (ほかの人が
/// この口の位置を使っていればふつうの道へ)、写せたぶんだけ位置を進める。git status、du、rg はディレクトリごとに 2 度
/// ずつ呼ぶ (2 度目は 0 で終わり)。ふつうの道の覚え (OpenFile の dirents) にはさわらない: 位置は名前ごとに決まっているので、どちらで
/// 読みついでも同じ並び。ext4 を読んで写すあいだは門の外で (門の中で読むと、そのあいだ、同じ表のほかのスレッドの close が
/// みな待ち、close を待つほかのスレッドの open や stat も待った)。Linux の __fget と同じく、表を見ているのは引くときだけ
// [lockless]
pub fn fast_getdents(me: &proc::Proc, fd: u64, va: usize, len: usize) -> Option<i64> {
    let r = fast_getdents_inner(me, fd, va, len);
    FAST_DENTS.count(r.err().unwrap_or(0));
    r.ok()
}

/// fast_getdents の中身。Err はふつうの道へ行ったわけ (FAST_DENTS の番号)
// [lockless]
fn fast_getdents_inner(me: &proc::Proc, fd: u64, va: usize, len: usize) -> Result<i64, usize> {
    let len = len.min(DENTS_MAX);
    use core::sync::atomic::Ordering::Relaxed;
    if len == 0 || crate::debug::FAIL_ON.load(Relaxed) || crate::vfs::notify::ACCESS_WATCHED.load(Relaxed) != 0 {
        return Err(1);
    }
    let files = me.files.as_ref().ok_or(1usize)?;
    // ほかのスレッドと分けている表は門を通って見る (見ているあいだ、fd は閉じられず、表も動かない)
    let gate = || if files.private() { Ok(None) } else { files.get().gate.read().map(Some).ok_or(1usize) };
    let g = gate()?;
    let f = files.get().get(fd).ok_or(1usize)?;
    // 位置の札は、終わりまで持つ (札は表の外にあるので、門を出ても、閉じられてもよい)
    let _pos = pos_fast(f).ok_or(3usize)?;
    let was = Rc::as_ptr(f);
    // ほかのプロセスが大きなロックの中で借りているかもしれないので、借りずに見る (位置は札を持つ人だけが使う)
    let of = unsafe { &*f.as_ptr() };
    if of.flags & O_PATH != 0 {
        return Err(1);
    }
    let Kind::Inode(ino, _) = &of.kind else { return Err(1) };
    if !crate::vfs::atime_fresh(ino, of.flags) {
        return Err(5);
    }
    let (dir, serial, pos) = (ino.id(), of.serial, of.offset as u64);
    drop(g);
    // 読み終えた口 (2 度目の呼び出し) は、ディレクトリを読みなおさない
    if pos >= i64::MAX as u64 && crate::fastdir::dir_alive(dir) {
        return Ok(0);
    }
    let mut names = Vec::new();
    let (list, end) = crate::fastdir::readdir(dir, pos, len, &mut names).ok_or(2usize)?;
    let mut out: Vec<u8> = Vec::with_capacity(len);
    // 終わりまで返したら位置は終わり (もっと先にいたなら、そのまま)
    let mut next_pos = end.max(pos);
    for (k, &(_, ino, mode, at, nlen)) in list.iter().enumerate() {
        let name = &names[at as usize..at as usize + nlen as usize];
        let next = list.get(k + 1).map_or(end, |e| e.0);
        let reclen = (19 + name.len() + 1 + 7) & !7;
        if out.len() + reclen > len {
            if out.is_empty() {
                return Err(4);
            }
            next_pos = list[k].0;
            break;
        }
        let start = out.len();
        out.extend_from_slice(&ino.to_le_bytes());
        out.extend_from_slice(&(next as i64).to_le_bytes());
        out.extend_from_slice(&(reclen as u16).to_le_bytes());
        out.push(dtype(mode));
        out.extend_from_slice(name);
        out.resize(start + reclen, 0);
    }
    if !me.pt().copy_out_fast(va, &out) {
        return Err(4);
    }
    // 位置を進めるのは、いまも同じ口のときだけ。読んでいるあいだに閉じられていれば、ふつうの道が答える (そこにあるものか EBADF)
    let _g = gate()?;
    let f = files.get().get(fd).filter(|f| Rc::as_ptr(f) == was).ok_or(1usize)?;
    let of = unsafe { &mut *f.as_ptr() };
    if of.serial != serial {
        return Err(1);
    }
    // 読み終えていれば (位置がもう終わりでも) 終わりに
    of.offset = next_pos as usize;
    Ok(out.len() as i64)
}

/// 大きなロックなしの pread64 (syscall::fast): ext4 のふつうのファイルで、読むところがページキャッシュに全部
/// あるとき。オフセットを動かさないので、fd の表をほかのスレッドと分けていても (門を通って) 読める
// [lockless]
pub fn fast_pread(me: &proc::Proc, fd: u64, va: usize, len: usize, off: i64) -> Option<i64> {
    const MAX: usize = 256 * 1024;
    if len == 0 || len > MAX || off < 0 || crate::vfs::notify::ACCESS_WATCHED.load(core::sync::atomic::Ordering::Relaxed) != 0 || crate::debug::FAIL_ON.load(core::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let files = me.files.as_ref()?;
    let _gate = if files.private() { None } else { Some(files.get().gate.read()?) };
    let f = files.get().get(fd)?;
    // ほかのプロセス (fork で分けた) が大きなロックの中で借りているかもしれないので、借りずに見る。
    // 開いたファイルの種類と口 (flags の読み書き) はあとで変わらない
    let of = unsafe { &*f.as_ptr() };
    if !of.readable() {
        return None;
    }
    let Kind::Inode(ino, _) = &of.kind else { return None };
    if !ino.page_cacheable() && !ino.fast_stat() || !crate::vfs::atime_fresh(ino, of.flags) {
        return None;
    }
    read_now(me, ino, off as usize, va, len).map(|n| n as i64)
}

/// 大きなロックなしの pwrite64 (syscall::fast): ext4 のファイルの、ページキャッシュにある (ブロックのキャッシュのページ
/// そのもの) ところを、大きさを変えずに、inode の変わらない秒のうちに書きかえるだけのもの (vm::write_fast)。
/// O_DSYNC / O_SYNC / O_DIRECT で開いたもの、ほかはふつうの道へ (Linux と同じ順でエラーにする)
// [lockless]
pub fn fast_pwrite(me: &proc::Proc, fd: u64, va: usize, len: usize, off: i64) -> Option<i64> {
    const MAX: usize = 256 * 1024;
    const O_DSYNC: u32 = 0o10000;
    use abi::O_DIRECT;
    if len == 0 || len > MAX || off < 0 || crate::debug::FAIL_ON.load(core::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let files = me.files.as_ref()?;
    let _gate = if files.private() { None } else { Some(files.get().gate.read()?) };
    let f = files.get().get(fd)?;
    // fast_pread と同じく借りずに見る (開いたファイルの種類と口はあとで変わらない)
    let of = unsafe { &*f.as_ptr() };
    // RLIMIT_FSIZE があればふつうの道で (vfs::fsize_write)
    if !of.writable() || of.flags & (O_DSYNC | O_DIRECT) != 0 || me.fsize_max != proc::RLIM_INFINITY {
        return None;
    }
    let Kind::Inode(ino, _) = &of.kind else { return None };
    let paged = ino.page_cacheable();
    if !paged && !ino.fast_stat() {
        return None;
    }
    if paged
        && let Some(n) = crate::vm::write_fast(me.pt(), ino.id(), off as usize, va, len)
    {
        return Some(n as i64);
    }
    // ちょうど終わりからの pwrite (ファイルを伸ばす) は、write の書きたしと同じ道で (Inode::fast_append: いまの終わりで
    // なければ何もせずにふつうの道へ。tmpfs は、どの位置でも)。O_APPEND で開いたものも off に (aios がえらんだちがい pwrite-append: pwrite_flags
    // と同じ)。位置は変えない
    if of.label.is_some() || MODIFY_WATCHED.load(core::sync::atomic::Ordering::Relaxed) != 0 {
        return None;
    }
    let mut data = crate::heap::try_vec(len, false).ok()?;
    if !me.pt().copy_in_nofault(va, &mut data) {
        return None;
    }
    let (n, _) = ino.fast_append(Some(off as usize), &data)?;
    FAST_WRITE.count(0);
    Some(n as i64)
}

/// 大きなロックなしの write (syscall::fast): ふつうのファイルの終わりへの書きたし (Inode::fast_append: ext4 の、最後の
/// extent がそのまま伸びるもの。tmpfs は、どの位置でも)。fd の表が自分だけで、開いたファイルを持っているのが自分だけ (dup も fork もしていない:
/// 位置を変えるので)、1 バイトから FAST_WRITE_MAX (ext4 の FAST_APPEND_MAX と同じ 1 MiB) まで。中身はロックを取る前にカーネルの入れ物に写す (ページが写って
/// いなければふつうの道へ)。O_DSYNC / O_SYNC / O_DIRECT、開いたときの LSM のラベルのあるもの (file_permission)、IN_MODIFY
/// の見張りがあるとき (ふつうの道ができごとを出す)、わざとしくじらせる決まりのあるとき (fail.rs) は、ふつうの道へ
// [lockless]
pub fn fast_write_file(me: &proc::Proc, fd: u64, va: usize, len: usize) -> Option<i64> {
    const FAST_WRITE_MAX: usize = 1024 * 1024;
    const O_DSYNC: u32 = 0o10000;
    use abi::O_DIRECT;
    if len == 0
        || len > FAST_WRITE_MAX
        || crate::debug::FAIL_ON.load(core::sync::atomic::Ordering::Relaxed)
        || MODIFY_WATCHED.load(core::sync::atomic::Ordering::Relaxed) != 0
        || me.fsize_max != proc::RLIM_INFINITY
    {
        return None;
    }
    let files = me.files.as_ref().filter(|f| f.private())?;
    let f = files.get().get(fd)?;
    if Rc::strong_count(f) != 1 {
        return None;
    }
    // 表も開いたファイルも自分だけなので、借りずに見て、位置を書く (ほかの大きなロックなしの道と同じ。ほかのプロセスが
    // pidfd_getfd で写したばかりかもしれないので、位置の札を持って)
    let _pos = pos_fast(f)?;
    let of = unsafe { &mut *f.as_ptr() };
    if !of.writable() || of.flags & (O_PATH | O_DSYNC | O_DIRECT) != 0 || of.label.is_some() {
        return None;
    }
    let Kind::Inode(ino, _) = &of.kind else { return None };
    let mut data = crate::heap::try_vec(len, false).ok()?;
    if !me.pt().copy_in_nofault(va, &mut data) {
        return None;
    }
    let off = if of.flags & O_APPEND != 0 { None } else { Some(of.offset) };
    let (n, end) = ino.fast_append(off, &data)?;
    FAST_WRITE.count(0);
    of.offset = end;
    Some(n as i64)
}

/// パイプ (key はその PipeCell の場所) で眠っているもの、poll / epoll で待っているものを起こす (大きなロックを持って)
pub fn wake_key(key: usize) {
    proc::wakeup(key);
    proc::poll_wake(key);
}

/// poll / select が待っているあいだ、見ているパイプに印をつける (watchers)。大きなロックなしの read/write
/// (fast_rw) は、印のあるパイプでは起こしを頼む。readiness を見る前につけること
/// AF_UNIX のソケットも (unix::fast_rw)
pub struct PollWatch(crate::heap::Bag<Rc<PipeCell>>, crate::heap::Bag<Rc<dyn FileOps>>);

impl PollWatch {
    pub fn new() -> Self {
        PollWatch(crate::heap::Bag::new(), crate::heap::Bag::new())
    }

    pub fn add(&mut self, f: &FileRef) {
        match &f.borrow().kind {
            Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) => {
                p.borrow_mut().watchers += 1;
                self.0.push(p.clone());
            }
            Kind::Ops(o) => {
                o.watch(true);
                self.1.push(o.clone());
            }
            _ => {}
        }
    }
}

impl Drop for PollWatch {
    fn drop(&mut self) {
        for p in self.0.iter() {
            p.borrow_mut().watchers -= 1;
        }
        for o in self.1.iter() {
            o.watch(false);
        }
    }
}

/// epoll に登録した (Pipe::epolled と、AF_UNIX のソケットの epolled)
pub fn mark_epolled(f: &FileRef) {
    match &f.borrow().kind {
        Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::PipeRw(p) => p.borrow_mut().epolled = true,
        Kind::Ops(o) => o.mark_epolled(),
        _ => {}
    }
}

/// パイプの中身のロック。ふだんは大きなロックの中で使うが、大きなロックなしの read/write (Pipe::fast_rw)
/// とも分けあう。持ったまま眠らないこと。同じ CPU が二重に取ったら (持ったまま眠ったときも) 止める
pub struct PipeCell {
    owner: core::sync::atomic::AtomicUsize,
    inner: crate::spinlock::SpinLock<Pipe>,
    /// fstat に見せる持ち主 (作った人) と許可 (fchmod で変わる)。Linux の pipefs の inode と同じ
    pub uid: core::sync::atomic::AtomicU32,
    pub gid: core::sync::atomic::AtomicU32,
    pub perm: core::sync::atomic::AtomicU32,
    /// 時刻 (ns)。utimensat で決められる (書いても変えない: Linux 6.7 からの anon_pipe_write。名前つきのパイプ (FIFO)
    /// の時刻はそのファイルシステムの inode のもの: OpenFile の fifo)
    pub mtime: core::sync::atomic::AtomicU64,
    pub ctime: core::sync::atomic::AtomicU64,
    /// fstat の ino と /proc/PID/fd の pipe:[N]。作るたびに 1 つ進め、使いまわさない (Linux の pipefs の get_next_ino)
    pub ino: u64,
}

/// 次のパイプの ino
static PIPE_INO: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

pub struct PipeGuard<'a> {
    g: crate::spinlock::Guard<'a, Pipe>,
    owner: &'a core::sync::atomic::AtomicUsize,
}

impl PipeCell {
    pub fn new(p: Pipe) -> Self {
        use core::sync::atomic::AtomicU32;
        use core::sync::atomic::AtomicU64;
        let c = crate::cred::current();
        let t = crate::timer::coarse_epoch_ns();
        let ino = PIPE_INO.fetch_add(1, core::sync::atomic::Ordering::Relaxed) & 0xffff_ffff;
        Self { owner: core::sync::atomic::AtomicUsize::new(0), inner: crate::spinlock::SpinLock::new(p), uid: AtomicU32::new(c.fsuid), gid: AtomicU32::new(c.fsgid), perm: AtomicU32::new(0o600), mtime: AtomicU64::new(t), ctime: AtomicU64::new(t), ino }
    }

    pub fn borrow_mut(&self) -> PipeGuard<'_> {
        use core::sync::atomic::Ordering::Relaxed;
        let me = crate::smp::id() + 1;
        if self.owner.load(Relaxed) == me {
            panic!("pipe: cpu{} locks a pipe twice", me - 1);
        }
        let g = self.inner.lock();
        self.owner.store(me, Relaxed);
        PipeGuard { g, owner: &self.owner }
    }

    pub fn borrow(&self) -> PipeGuard<'_> {
        self.borrow_mut()
    }
}

impl Drop for PipeGuard<'_> {
    fn drop(&mut self) {
        self.owner.store(0, core::sync::atomic::Ordering::Relaxed);
    }
}

impl core::ops::Deref for PipeGuard<'_> {
    type Target = Pipe;
    fn deref(&self) -> &Pipe {
        &self.g
    }
}

impl core::ops::DerefMut for PipeGuard<'_> {
    fn deref_mut(&mut self) -> &mut Pipe {
        &mut self.g
    }
}

impl Pipe {
    pub fn new() -> Result<(Kind, Kind), i64> {
        let p = Self::alloc(1)?;
        Ok((Kind::PipeRead(p.clone()), Kind::PipeWrite(p)))
    }

    /// 読む口と書く口が ends こずつのパイプ。ふつうの人は、持っているページの数で小さくなり、しまいには ENFILE (Linux の alloc_pipe_info)
    fn alloc(ends: usize) -> Result<Rc<PipeCell>, i64> {
        const ENFILE: i64 = 23;
        let mut count = crate::ns::Count::of(crate::cred::current(), crate::ns::PIPES);
        let mut cap = pipe_size();
        let held = count.put((cap / PGSIZE) as u32);
        if Self::over_soft(held) {
            cap = 2 * PGSIZE;
            if Self::over_hard(count.put(2)) {
                return Err(-ENFILE);
            }
        }
        let n = ends as u64;
        Ok(Rc::new(PipeCell::new(Pipe { data: PageQueue::new(), cap, count, readers: ends, writers: ends, r_opened: n, w_opened: n, generation: 0, wrote: 0, taken: 0, sleepers: 0, watchers: 0, epolled: false, fasync: false, taking: false, packets: false })))
    }

    /// 持っているパイプのページ held が、soft か hard をこえた、ふつうの人か (Linux の too_many_pipe_buffers_* と pipe_is_unprivileged_user)
    fn over_soft(held: u32) -> bool {
        let soft = PIPE_SOFT.load(core::sync::atomic::Ordering::Relaxed);
        soft != 0 && held as usize > soft && Self::plain() || Self::over_hard(held)
    }

    fn over_hard(held: u32) -> bool {
        let hard = crate::ns::init_max(crate::ns::PIPES);
        hard != 0 && held > hard && Self::plain()
    }

    fn plain() -> bool {
        let c = crate::cred::current();
        !c.capable(crate::cred::CAP_SYS_RESOURCE) && !c.capable(crate::cred::CAP_SYS_ADMIN)
    }

    /// F_SETPIPE_SZ (Linux の pipe_set_size): ふつうの人は fs.pipe-max-size まで、持っているページの数が多ければ広げられない (EPERM)。
    /// 使っている箱が入らなければ EBUSY
    pub fn set_size(&mut self, arg: u32) -> Result<i64, i64> {
        const EPERM: i64 = 1;
        const ENOMEM: i64 = 12;
        const EBUSY: i64 = 16;
        let want = round_pipe(arg)?;
        let grow = want > self.cap;
        if grow && want > PIPE_MAX.load(core::sync::atomic::Ordering::Relaxed) && !crate::cred::current().capable(crate::cred::CAP_SYS_RESOURCE) {
            return Err(-EPERM);
        }
        // (Linux は箱の表をひとかたまりで取るので、kmalloc の上限で ENOMEM)
        if want > 256 << 20 {
            return Err(-ENOMEM);
        }
        let held = self.count.put((want / PGSIZE) as u32);
        let r = if grow && Self::over_soft(held) {
            Err(-EPERM)
        } else if want / PGSIZE < self.used_slots() {
            Err(-EBUSY)
        } else {
            self.cap = want;
            Ok(want as i64)
        };
        self.count.put((self.cap / PGSIZE) as u32);
        r
    }

    pub fn len(&self) -> usize {
        self.data.len
    }

    /// read 1 回で読める長さ (小包のところまで)
    pub fn next_len(&self) -> usize {
        self.data.span(usize::MAX).0
    }

    /// want バイトの read で、入れ物に room バイトまでしかさわれないとき、読める長さ: まるごと入る箱まで (Linux の
    /// anon_pipe_read: 途中でさわれなくなった箱は、数えず残す)
    pub fn boxes(&self, want: usize, room: usize) -> usize {
        let mut n = 0;
        for &(_, r, w, _) in &self.data.pages {
            let k = (w - r).min(want - n);
            if k == 0 || n + k > room {
                break;
            }
            n += k;
        }
        n
    }

    /// 読む口の数 (sysfile の write_flags: 入れ物を写す前に EPIPE を見るため)
    pub fn readers(&self) -> usize {
        self.readers
    }

    /// 箱の数 (Linux の max_usage: パイプの大きさ / 4KiB)
    // [lockless]
    pub fn slots(&self) -> usize {
        (self.cap / PGSIZE).max(1)
    }

    /// 使っている箱の数
    // [lockless]
    pub fn used_slots(&self) -> usize {
        self.data.pages.len()
    }

    /// 箱がみなうまっている (Linux の pipe_full。write は端数を前の箱に足せるときのほか、入らない)
    // [lockless]
    pub fn full(&self) -> bool {
        self.used_slots() >= self.slots()
    }

    /// n バイトの write (の初め) が、いま入るバイト数
    // [lockless]
    pub fn write_room(&self, n: usize) -> usize {
        self.data.write_room(n, self.slots(), true)
    }

    /// FIFO を開く。相手 (読み手なら書き手) が来るまで待つ (nonblock なら待たない)
    pub fn open_fifo(p: &Rc<PipeCell>, read: bool, write: bool, nonblock: bool) -> Result<Kind, i64> {
        const ENXIO: i64 = 6;
        // 待ち始めたときの相手の開いた回数
        let seen = {
            let mut pp = p.borrow_mut();
            if write && !read && nonblock && pp.readers == 0 {
                return Err(-ENXIO);
            }
            if read {
                pp.readers += 1;
                pp.r_opened += 1;
            }
            if write {
                pp.writers += 1;
                pp.w_opened += 1;
            }
            if read { pp.w_opened } else { pp.r_opened }
        };
        Pipe::wake(p);
        let kind = match (read, write) {
            (true, true) => Kind::PipeRw(p.clone()),
            (true, false) => Kind::PipeRead(p.clone()),
            _ => Kind::PipeWrite(p.clone()),
        };
        if !(read && write) && !nonblock {
            // 相手がいるか、待っている間に一度でも来たら進む
            loop {
                let pp = p.borrow_mut();
                let (now, opened) = if read { (pp.writers, pp.w_opened) } else { (pp.readers, pp.r_opened) };
                if now > 0 || opened != seen {
                    break;
                }
                if let Err(e) = Pipe::sleep(p, pp) {
                    // シグナルで開けなかった: 数えた口をもどす (Linux の fifo_open の err_rd と err_wr。もどさないと、いない
                    // 相手がいることになり、書く人が EPIPE にも ENXIO にもならない)
                    let mut pp = p.borrow_mut();
                    pp.readers -= read as usize;
                    pp.writers -= write as usize;
                    pp.generation += 1;
                    drop(pp);
                    Pipe::wake(p);
                    return Err(e);
                }
            }
        }
        Ok(kind)
    }

    /// 誰も開いていない FIFO 用
    pub fn empty() -> Result<Rc<PipeCell>, i64> {
        Self::alloc(0)
    }

    /// 大きなロックなしの read / write (syscall::fast)。パイプで、眠らずにすむときだけ。ほかは None で
    /// ふつうの道へ: fd の表をほかのスレッドが変えている途中、読むのに中身がない、書くのに全部は入らない・
    /// 読み手がいない、ユーザーのメモリが写っていない (ページフォルトになる)。
    /// 眠っている人や poll / epoll で待っている人がいれば、起こすのは大きなロックを持つ CPU に頼む (smp::defer_wake)
    // [lockless]
    pub fn fast_rw(me: &proc::Proc, fd: u64, buf: usize, len: usize, write: bool) -> Option<i64> {
        let r = Pipe::fast_rw_inner(me, fd, buf, len, write);
        FAST_RW.count(r.err().unwrap_or(0));
        r.ok()
    }

    /// うまくいけば Ok、ふつうの道へ行くなら Err(わけ: FAST_RW の番号)
    // [lockless]
    fn fast_rw_inner(me: &proc::Proc, fd: u64, buf: usize, len: usize, write: bool) -> Result<i64, usize> {
        if len == 0 || len > PIPE_SIZE {
            return Err(2);
        }
        let files = me.files.as_ref().ok_or(3usize)?;
        // ほかのスレッドと分けている表なら、門 (proc::Gate) を通って見る: 見ているあいだは、ほかの CPU が
        // fd を閉じたり表を伸ばしたりしない (変える側が待つ)。だれかが変えている途中ならふつうの道へ
        let _gate = if files.private() { None } else { Some(files.get().gate.read().ok_or(3usize)?) };
        let f = files.get().get(fd).ok_or(4usize)?;
        // ほかのプロセス (fork で分けた) が大きなロックの中で借りているかもしれないので、借りずに見る。
        // パイプの口の種類はあとで変わらない
        let of = unsafe { &*f.as_ptr() };
        let p = match (&of.kind, write) {
            (Kind::PipeRead(p), false) | (Kind::PipeWrite(p), true) => p,
            _ => return Err(4),
        };
        // 名前つきのパイプ (FIFO) は、inode の時刻と inotify があるのでふつうの道で (fifo_used)。開いたときに決まり、
        // あとで変わらない
        if of.fifo.is_some() {
            return Err(13);
        }
        // O_ASYNC の口があれば、知らせるのはふつうの道で
        if p.borrow().fasync {
            return Err(12);
        }
        if write {
            let mut tmp = Vec::with_capacity(len);
            unsafe { tmp.set_len(len) };
            if !me.pt().copy_in_nofault(buf, &mut tmp) {
                return Err(5);
            }
            let mut pp = p.borrow_mut();
            if pp.readers == 0 || pp.write_room(len) < len {
                return Err(8);
            }
            let slots = pp.slots();
            let packet = unsafe { core::ptr::read_volatile(&of.flags) } & abi::O_DIRECT != 0;
            pp.data.push_write(&tmp, slots, true, packet).map_err(|_| 9usize)?;
            pp.generation += 1;
            pp.wrote += len as u64;
            let wake = pp.sleepers > 0 || pp.watchers > 0 || pp.epolled;
            drop(pp);
            // 待っている人がいれば、起こすのは大きなロックを持っている CPU に頼む (入れたあとで)
            if wake {
                FAST_RW.count(6);
                crate::smp::defer_wake(Rc::as_ptr(p) as usize);
            }
            Ok(len as i64)
        } else {
            let mut pp = p.borrow_mut();
            if pp.taking {
                return Err(10);
            }
            if pp.data.len == 0 {
                // 空でも、書き手がいなければ終わり (0)、O_NONBLOCK なら EAGAIN: どちらも眠らず、何も変えない (Linux の
                // pipe_read と同じ)。イベントループは起こしの印のパイプを EAGAIN まで読むので、それがみな大きなロックを
                // 取っていた (Firefox で 3000 回、1 回 160 µs)。待つものだけふつうの道で眠る
                if pp.writers == 0 || unsafe { core::ptr::read_volatile(&of.flags) } & O_NONBLOCK != 0 {
                    FAST_RW.count(7);
                    return Ok(if pp.writers == 0 { 0 } else { -11 }); // EAGAIN
                }
                return Err(10);
            }
            let (n, gone) = pp.data.span(len);
            let mut tmp = Vec::with_capacity(n);
            unsafe { tmp.set_len(n) };
            pp.data.pop(&mut tmp[..n], false);
            // 写せたときだけ取り除く (ページがなければ、何も変えずにふつうの道へ)
            if !me.pt().copy_out_nofault(buf, &tmp[..n]) {
                return Err(11);
            }
            pp.data.skip(gone);
            pp.taken += gone as u64;
            let wake = pp.sleepers > 0 || pp.watchers > 0 || pp.epolled;
            drop(pp);
            if wake {
                FAST_RW.count(6);
                crate::smp::defer_wake(Rc::as_ptr(p) as usize);
            }
            Ok(n as i64)
        }
    }

    /// 眠る (pp を持ったまま決めたこと: 中身がない、いっぱい ... のあとで)。眠っている数を pp の中で増やしてから
    /// 放すので、大きなロックなしの read/write (fast_rw) は、起こさずに進めてしまうことがない
    pub fn sleep(p: &Rc<PipeCell>, mut pp: PipeGuard<'_>) -> Result<(), i64> {
        pp.sleepers += 1;
        drop(pp);
        let r = proc::sleep(Rc::as_ptr(p) as usize);
        p.borrow_mut().sleepers -= 1;
        r
    }

    pub fn wake(p: &Rc<PipeCell>) {
        wake_key(Rc::as_ptr(p) as usize);
    }

    /// 読む。peek なら取り除かない (tee 用)。読んだら (空で EAGAIN や終わりでも) 書く口の O_ASYNC の表に POLL_OUT を
    /// (Linux の pipe_read: 待っていてシグナルで起きたときと、0 バイトの読みはのぞく)
    pub fn read_ex(p: &Rc<PipeCell>, dst: &mut [u8], peek: bool, nonblock: bool) -> Result<usize, i64> {
        let r = Pipe::read_inner(p, dst, peek, nonblock);
        if !peek && !dst.is_empty() && !matches!(r, Err(e) if e != -11) && p.borrow().fasync {
            crate::fasync::pipe_writers(p);
        }
        r
    }

    fn read_inner(p: &Rc<PipeCell>, dst: &mut [u8], peek: bool, nonblock: bool) -> Result<usize, i64> {
        let _p = crate::debug::span("file:pipe_read");
        loop {
            let mut pp = p.borrow_mut();
            if pp.taking {
                Pipe::sleep(p, pp)?;
                continue;
            }
            if pp.data.len > 0 {
                let (n, gone) = pp.data.span(dst.len());
                pp.data.pop(&mut dst[..n], false);
                if !peek {
                    pp.data.skip(gone);
                    pp.taken += gone as u64;
                }
                drop(pp);
                Pipe::wake(p);
                return Ok(n);
            }
            if pp.writers == 0 {
                return Ok(0);
            }
            if nonblock {
                return Err(-11); // EAGAIN
            }
            Pipe::sleep(p, pp)?;
        }
    }

    /// nonblock なら、書けるだけ書いて、1 バイトも書けなければ EAGAIN。入れ方は Linux の anon_pipe_write
    /// (PageQueue): 初めに端数を前の箱に足せたら足し、あとは箱があくだけ
    /// packet (O_DIRECT の口) なら小包で
    fn write(p: &Rc<PipeCell>, src: &[u8], nonblock: bool, packet: bool) -> Result<usize, i64> {
        let r = Pipe::write_inner(p, src, nonblock, packet);
        // 読む口の O_ASYNC の表に POLL_IN (Linux の pipe_write: EPIPE や EAGAIN でも。0 バイトはのぞく)
        if !src.is_empty() && p.borrow().fasync {
            crate::fasync::pipe_readers(p);
        }
        r
    }

    fn write_inner(p: &Rc<PipeCell>, src: &[u8], nonblock: bool, packet: bool) -> Result<usize, i64> {
        let _p = crate::debug::span("file:pipe_write");
        let mut done = 0;
        let mut first = true;
        while done < src.len() {
            let before = done;
            {
                let mut pp = p.borrow_mut();
                if pp.readers == 0 {
                    return if done > 0 { Ok(done) } else { Err(-EPIPE) };
                }
                let k = pp.data.write_room(src.len() - done, pp.slots(), first);
                if k > 0 {
                    let slots = pp.slots();
                    let k = match pp.data.push_write(&src[done..], slots, first, packet) {
                        Ok(k) => k,
                        Err(e) if done == 0 => return Err(e),
                        Err(_) => return Ok(done),
                    };
                    pp.generation += 1;
                    pp.wrote += k as u64;
                    done += k;
                }
                first = false;
            }
            // 入れたときだけ起こす (いっぱいで入れられなかった書き手どうしが、起こしあって回りつづけないように)
            if done > before {
                Pipe::wake(p);
            }
            if done < src.len() {
                if nonblock {
                    const EAGAIN: i64 = 11;
                    return if done > 0 { Ok(done) } else { Err(-EAGAIN) };
                }
                // いっぱいのまま (起こしたあとに読まれていなければ) 眠る。眠る前に読む口の O_ASYNC の表へ
                if p.borrow().fasync {
                    crate::fasync::pipe_readers(p);
                }
                let pp = p.borrow_mut();
                if pp.readers > 0 && pp.full()
                    && let Err(e) = Pipe::sleep(p, pp)
                {
                    return if done > 0 { Ok(done) } else { Err(e) };
                }
            }
        }
        Ok(done)
    }
}

// ---- ブロックデバイス ----

/// pread の、ふつうのファイル (sysfile が、借りずに読む) でないもの: ディスクと画面は pos から、/dev/null と
/// /dev/zero と乱数は位置によらない。開いたファイルの位置は動かさない。位置のないものは ESPIPE
pub fn pread_dev(f: &FileRef, pos: usize, dst: &mut [u8]) -> Result<usize, i64> {
    if let Some(o) = placed(f) {
        return o.read_at(pos, dst);
    }
    match &f.borrow().kind {
        Kind::Null => Ok(0),
        Kind::Zero => {
            dst.fill(0);
            Ok(dst.len())
        }
        Kind::Random => {
            crate::rand::fill(dst);
            Ok(dst.len())
        }
        _ => Err(-ESPIPE),
    }
}

/// pwrite の、ふつうのファイルでないもの (pread_dev と同じ)
pub fn pwrite_dev(f: &FileRef, pos: usize, src: &[u8]) -> Result<usize, i64> {
    if let Some(o) = placed(f) {
        return o.write_at(pos, src);
    }
    match &f.borrow().kind {
        Kind::Null | Kind::Zero => Ok(src.len()),
        Kind::Random => {
            crate::rand::mix(src);
            Ok(src.len())
        }
        _ => Err(-ESPIPE),
    }
}

