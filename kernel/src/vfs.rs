// VFS: ファイルシステムの共通の形と、パスの探索、マウント
use crate::cell::Bkl;
use crate::home::{self, Home, Stone};
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::any::Any;

pub const EPERM: i64 = 1;
pub const ENOENT: i64 = 2;
pub const EEXIST: i64 = 17;
pub const EXDEV: i64 = 18;
pub const ENOTDIR: i64 = 20;
pub const EISDIR: i64 = 21;
pub const EINVAL: i64 = 22;
pub const ENOSPC: i64 = 28;
pub const ENODEV: i64 = 19;
pub const ENAMETOOLONG: i64 = 36;
pub const ENOTEMPTY: i64 = 39;
pub const ELOOP: i64 = 40;
pub const EOPNOTSUPP: i64 = 95;
pub const EIO: i64 = 5;

/// fchroot(FD_FAILFS_ROOT) の根 (Linux 7.4 の failfs: なにも見えない根)。パスにならない字なので、プロセスの根
/// (proc::Files の root) の印に使う: 絶対パスと / で始まるリンクは EOPNOTSUPP、cwd からの相対パスはそのまま (.. は
/// 名前空間のルートまで上がれる)
pub const FAILFS: &str = "\0failfs";

pub const S_IFMT: u32 = 0o170000;
pub const S_IFIFO: u32 = 0o010000;
pub const S_IFSOCK: u32 = 0o140000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFBLK: u32 = 0o060000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFLNK: u32 = 0o120000;

pub type InodeRef = Rc<dyn Inode>;

/// stat に必要なもの
#[derive(Clone, Copy, Default)]
pub struct Meta {
    pub ino: u64,
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub rdev: u64,
    pub blocks: u64,
    pub mtime: u64,
    pub ctime: u64,
    /// 読んだ時刻 (ns。持たないファイルシステムは mtime と同じ)
    pub atime: u64,
    /// 作った時刻 (ns。statx の STATX_BTIME。持たないファイルシステムは None)
    pub btime: Option<u64>,
}

impl Meta {
    pub fn is_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR
    }
}

/// ソケットの拡張属性 (Linux の sockfs の inode の sockfs_xattr_handlers): user.* を持ち (simple_xattr)、
/// system.sockprotoname はプロトコルの名前を読むだけ。user.* は、書いたあとで 128 こと値の和 128 KiB まで (Linux 7.5 の
/// simple_xattr_set_limited。7.4 までは先に足してみるので、128 こあれば書きかえも ENOSPC だった)。並びは書いた順
/// (書きかえは同じところ)
#[derive(Default)]
pub struct SockXattrs {
    list: Vec<(alloc::string::String, Vec<u8>)>,
    size: usize,
}

impl SockXattrs {
    const MAX_NR: usize = 128;
    const MAX_SIZE: usize = 128 << 10;
    const PROTONAME: &str = "system.sockprotoname";
    const ENODATA: i64 = 61;
    const EAGAIN: i64 = 11;

    /// 読む (system.sockprotoname は名前と 0。user. と security. だけは EINVAL、ほかの名前空間と security.* は
    /// EOPNOTSUPP)
    pub fn get(&self, name: &str, proto: &str) -> Result<Vec<u8>, i64> {
        if name == Self::PROTONAME {
            let mut v = proto.as_bytes().to_vec();
            v.push(0);
            return Ok(v);
        }
        if name == "security." {
            return Err(-EINVAL);
        }
        match name.strip_prefix("user.") {
            Some("") => Err(-EINVAL),
            Some(_) => self.list.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()).ok_or(-Self::ENODATA),
            None => Err(-EOPNOTSUPP),
        }
    }

    /// 書く・消す (value が None。消すのは XATTR_REPLACE で: Linux の __vfs_removexattr)。security.* は LSM にまかせる
    /// (sockfs_security_xattr_set の EAGAIN: 書くのは __vfs_setxattr_noperm で EOPNOTSUPP に、消すのはそのまま)
    pub fn set(&mut self, name: &str, value: Option<&[u8]>, flags: u32) -> Result<(), i64> {
        let user = match name.strip_prefix("user.") {
            Some("") => return Err(-EINVAL),
            None if name == "security." => return Err(-EINVAL),
            Some(_) => true,
            None => false,
        };
        if !user {
            let lsm = name.starts_with("security.") && value.is_none();
            return Err(if lsm { -Self::EAGAIN } else { -EOPNOTSUPP });
        }
        let at = self.list.iter().position(|(n, _)| n == name);
        // 書きかえは、増えるぶんだけを数える
        let (count, was) = at.map_or((self.list.len() + 1, 0), |i| (self.list.len(), self.list[i].1.len()));
        let full = value.is_some_and(|v| count > Self::MAX_NR || self.size + v.len().saturating_sub(was) > Self::MAX_SIZE);
        match (at, value) {
            (Some(_), _) if flags & 1 != 0 => Err(-EEXIST),
            (None, _) if flags & 2 != 0 => Err(-Self::ENODATA),
            _ if full => Err(-ENOSPC),
            (Some(i), Some(v)) => {
                self.size = self.size - self.list[i].1.len() + v.len();
                self.list[i].1 = v.to_vec();
                Ok(())
            }
            (Some(i), None) => {
                self.size -= self.list.remove(i).1.len();
                Ok(())
            }
            (None, Some(v)) => {
                self.size += v.len();
                self.list.push((name.into(), v.to_vec()));
                Ok(())
            }
            (None, None) => Ok(()),
        }
    }

    /// 名前の一覧 (Linux の sockfs_listxattr: user.* のあとに system.sockprotoname)
    pub fn names(&self) -> Vec<alloc::string::String> {
        let mut v: Vec<alloc::string::String> = self.list.iter().map(|(n, _)| n.clone()).collect();
        v.push(Self::PROTONAME.into());
        v
    }
}

/// create で作るもの
pub enum NewNode {
    File,
    Dir,
    Symlink(String),
    Dev(u32, u32),
    /// ブロックデバイス (major, minor)
    Blk(u32, u32),
    Fifo,
    /// unix ソケットの名前 (bind が作る。開けない)
    Sock,
}

impl NewNode {
    pub fn type_bits(&self) -> u32 {
        match self {
            NewNode::File => S_IFREG,
            NewNode::Dir => S_IFDIR,
            NewNode::Symlink(_) => S_IFLNK,
            NewNode::Dev(..) => S_IFCHR,
            NewNode::Blk(..) => S_IFBLK,
            NewNode::Fifo => S_IFIFO,
            NewNode::Sock => S_IFSOCK,
        }
    }
}

pub struct DirEntry {
    pub name: String,
    pub ino: u64,
    pub mode: u32,
}

/// 1 つのファイルシステムの中のもの (ファイル、ディレクトリ、リンク、デバイス)
/// 写したところのフォルトの先読みの知らせ (Linux の vma の VM_RAND_READ (MADV_RANDOM)、VM_SEQ_READ (MADV_SEQUENTIAL)、
/// VM_EXEC と、写しのファイルのページの範囲 [first, end))
#[derive(Clone, Copy, Default)]
pub struct FaultRa {
    pub rand: bool,
    pub seq: bool,
    pub exec: bool,
    pub first: u64,
    pub end: u64,
}

pub trait Inode {
    /// (ファイルシステムの番号, inode 番号)
    fn id(&self) -> (usize, u64);
    fn meta(&self) -> Meta;
    fn as_any(&self) -> &dyn Any;

    fn read_at(&self, off: usize, buf: &mut [u8]) -> Result<usize, i64>;
    fn write_at(&self, off: usize, buf: &[u8]) -> Result<usize, i64>;
    /// O_APPEND の write: いまの終わりから書く。答えは (書いた数, 書きはじめ)。大きなロックなしで書きたせるもの (ext4 の
    /// fast_append) は、終わりを読むのと書くのを、書きたしと同じロックの中で (Linux の generic_write_checks は i_rwsem の中)
    fn write_append(&self, buf: &[u8]) -> Result<(usize, usize), i64> {
        let off = self.meta().size as usize;
        self.write_at(off, buf).map(|n| (n, off))
    }
    /// read をページキャッシュ (vm.rs) を通してよいか: 中身が変わるときにかならず vm::file_changed を呼ぶ
    /// ファイルシステム (ext4) のもの。procfs のように読むたびに作るものは false
    /// posix_fadvise の DONTNEED: off から len バイト (0 なら終わりまで) の、まだ書いていないキャッシュを外す
    /// (ファイルシステムの側: ページキャッシュは vm::uncache)
    fn uncache(&self, _off: u64, _len: u64) {}
    /// ふつうのファイルの foff (ページの境目) のページそのもの (ファイルシステムが持っている 1 枚: ext4 ならブロックの
    /// キャッシュのページ、tmpfs ならファイルのページ。参照をひとつ足して返す。使い終えたら kalloc::put)。
    /// read / write / 写し (mmap) がみな同じ 1 枚を見るので、どれで書いてもほかにすぐ映る (vm.rs の「ファイルのページは 1 枚」)。
    /// Ok(None) は穴 (ブロックがない: vm.rs が 0 のページを持ち、ブロックをとるとき adopt_hole でそのページを使ってもらう)。
    /// alloc なら、ブロックをとって (穴の 0 のページを引きとって) 書けるようにする (写しに書くとき: Linux の page_mkwrite)。
    /// ファイルの終わりの先 (同じページの中) は 0 にしてある。ページで持たないもの (procfs、ブロックがページでないもの) は ENODEV
    fn page_frame(&self, _foff: usize, _alloc: bool) -> Result<Option<*mut u8>, i64> {
        Err(-ENODEV)
    }
    /// 写し (MAP_SHARED) で foff のページに書いた (書いていた): ディスクに書き出す印をつけ、touch なら更新時刻をいまに
    /// (はじめて書いたとき。Linux の page_mkwrite の file_update_time)
    fn page_written(&self, _foff: usize, _touch: bool) -> Result<(), i64> {
        Ok(())
    }
    /// 写し (MAP_SHARED) で書いたページを書き戻すと、どこかへ書くか (ディスク、読んだ写しの持ち主)。false (tmpfs: ページが
    /// そのままファイルの中身) なら、vm::sync_shared は書き戻さず、書いた印も消さない (消すと、画面のバッファのような
    /// memfd に書くたびに、書き出しのあとごとにフォルトになる)
    fn mapped_writeback(&self) -> bool {
        true
    }
    /// mmap で写す前に (Linux の f_op->mmap でファイルシステムが断るところ: FUSE の FOPEN_DIRECT_IO の口の MAP_SHARED は
    /// ENODEV)。shared は MAP_SHARED
    fn mmap_check(&self, _shared: bool) -> Result<(), i64> {
        Ok(())
    }
    /// ページで持たないもの (page_frame が ENODEV) を写したところのフォルトで読む (Linux の filemap_fault の read-around:
    /// FUSE は FOPEN_DIRECT_IO の口でもページのキャッシュに)。ra は写しの先読みの知らせ。既定は read_at
    fn fault_read(&self, off: usize, buf: &mut [u8], _ra: &FaultRa) -> Result<usize, i64> {
        self.read_at(off, buf)
    }
    /// ページのキャッシュの知らせ (posix_fadvise の advice: NORMAL 0、RANDOM 1、SEQUENTIAL 2、WILLNEED 3、DONTNEED 4、
    /// NOREUSE 5。readahead(2) と madvise の WILLNEED も WILLNEED で)。off から len バイト (0 なら終わりまで)。先読みを
    /// 自分でするもの (FUSE: Linux の generic_fadvise) だけ
    fn fadvise(&self, _advice: u64, _off: u64, _len: u64) {}
    /// ページで持たないものの、写し (MAP_SHARED) で書いたページを書き出す (Linux の writepages: FUSE は WRITE_CACHE の
    /// WRITE を、だれでもないものとして)。既定は write_at
    fn write_page(&self, off: usize, buf: &[u8]) -> Result<(), i64> {
        self.write_at(off, buf).map(|_| ())
    }
    /// write_page に続いたページをいくつまでまとめてよいか (FUSE: max_pages と max_write まで。既定は 1 ページずつ)
    fn write_pages_max(&self) -> usize {
        1
    }
    /// fsync / fdatasync / msync (MS_SYNC) を、ファイルシステムがファイルごとに受ける (FUSE: 写しで書いたページを書き
    /// 出してから FSYNC)。None なら受けない (aios はみなを書く: sysfile::sync_file)
    fn fsync_file(&self, _datasync: bool) -> Option<Result<(), i64>> {
        None
    }
    /// 中身をためるファイルシステムのふつうのファイル (ext4、vfat、tmpfs、FUSE: Linux の FMODE_CAN_ODIRECT と、さわれない
    /// 入れ物でもさわれるところまで書く generic_perform_write)。読み書きのたびに文字を作るもの (/proc、/sys、cgroup など)
    /// は false
    fn holds_data(&self) -> bool {
        false
    }
    // [lockless]
    fn page_cacheable(&self) -> bool {
        false
    }
    /// 読まれるときに文字で作る中身 (/proc) のみな。開いた口ごとに 1 度作って、つづきはそれを切って渡す (file::read_text。
    /// Linux の seq_file)。None なら read_at で
    fn text(&self) -> Option<Result<String, i64>> {
        None
    }
    /// 拡張属性 (Linux の xattr_handler)。name は名前空間つき ("user.a")。持たないファイルシステムは EOPNOTSUPP (Linux の
    /// IOP_XATTR のない inode: 手本の Linux の tmpfs も TMPFS_XATTR なし)。許しは呼ぶほう (sysfile の xattr_permission)
    fn getxattr(&self, _name: &str) -> Result<Vec<u8>, i64> {
        Err(-EOPNOTSUPP)
    }
    /// 拡張属性があるかもしれないか (安く: ext4 は inode の中か xattr のブロックがあれば)。ないなら書くときに
    /// security.capability を見ない (Linux の S_NOSEC のかわり)
    fn may_have_xattrs(&self) -> bool {
        false
    }
    /// value が None なら消す (なければ ENODATA)。flags は XATTR_CREATE (1: あれば EEXIST) と XATTR_REPLACE (2: なければ
    /// ENODATA)
    fn setxattr(&self, _name: &str, _value: Option<&[u8]>, _flags: u32) -> Result<(), i64> {
        Err(-EOPNOTSUPP)
    }
    /// 名前の一覧 (名前空間つき。trusted.* は呼ぶほうが CAP_SYS_ADMIN でなければ外す)
    fn listxattr(&self) -> Result<Vec<String>, i64> {
        Ok(Vec::new())
    }
    /// POSIX ACL を持つ (Linux の IS_POSIXACL)。持たなければ getxattr、setxattr、removexattr の system.posix_acl_* は
    /// EOPNOTSUPP (手本の Linux の ext4 と tmpfs も ACL なし)
    fn posix_acl(&self) -> bool {
        false
    }
    /// ACL (Linux の i_op->get_acl。kind は acl::kind)。Ok(None) は ACL がない
    fn get_acl(&self, _kind: usize) -> Result<Option<acl::Acl>, i64> {
        Ok(None)
    }
    /// ACL を書く (None は消す: Linux の i_op->set_acl)。形と許しは呼ぶほう (sysfile)
    fn set_acl(&self, _kind: usize, _acl: Option<&acl::Acl>) -> Result<(), i64> {
        Err(-EOPNOTSUPP)
    }
    /// foff のページがメモリにあるか (mincore: Linux のページキャッシュにあるか)。読みこみはしない。None は分からない
    /// (vm.rs の写しの表だけを見る)
    fn resident(&self, _foff: usize) -> Option<bool> {
        None
    }
    /// ファイルハンドル (name_to_handle_at。Linux の export_operations の encode_fh): (種類, 中身)。parent は
    /// AT_HANDLE_CONNECTABLE のディレクトリでないもの (親も入れる)。作れないファイルシステムは None
    fn encode_fh(&self, _parent: Option<&InodeRef>) -> Option<(i32, Vec<u8>)> {
        None
    }
    /// ハンドルを解けるか (fh_to_dentry) と、親つきのものも解けるか (fh_to_parent: AT_HANDLE_CONNECTABLE)
    fn can_decode_fh(&self) -> (bool, bool) {
        (false, false)
    }
    /// ファイルシステムの根 (me は self) から、ハンドル (種類, 中身) の inode と、わかれば根からのパス
    /// (open_by_handle_at)。なければ ESTALE
    fn decode_fh(&self, _me: &InodeRef, _ty: i32, _fh: &[u8]) -> Result<(InodeRef, Option<String>), i64> {
        Err(-116)
    }
    /// 長さ 0 の write も write_at に渡す (Linux の proc のファイルは 0 バイトでも書き手が呼ばれ、数として読めなければ
    /// EINVAL。ふつうのファイルは generic_write_checks で何もせず 0)
    fn writes_empty(&self) -> bool {
        false
    }
    /// パスの答えを覚えてよいか (名前が勝手に変わらないもの: ext4、tmpfs)。名前や属性を変えるときは dir_changed を呼ぶこと
    /// 中身 (meta) が変わるたびに statc::ino_bump を呼ぶので、大きなロックなしの stat (statc.rs) が答えてよい
    // [lockless]
    fn fast_stat(&self) -> bool {
        false
    }

    /// 大きなロックなしの read と getdents (vfs::atime_fresh) から: いまの Meta (ext4 だけ。ディスクを待つなら None)
    // [lockless]
    fn fast_meta(&self) -> Option<Meta> {
        None
    }
    /// 大きなロックなしの mmap (vm::fast_mmap_file) から: 同じファイルをさす新しい InodeRef と、いまの Meta。返す Rc は
    /// だれとも分けていない新しいもの (大きなロックなしの道で、分けている Rc の数を変えないため)。作れなければ None
    /// (ふつうの道で)。ext4 だけ (tmpfs の inode はそれ 1 つしかない)
    // [lockless]
    fn fast_dup(&self) -> Option<(InodeRef, Meta)> {
        None
    }

    /// 大きなロックなしの write (file::fast_write_file) から: off (None は O_APPEND: いまの終わり) がファイルの終わりのとき、
    /// buf を書きたす。(書いた数, 書いたあとの位置)。ふつうの道と同じ答えになるときだけ (ext4 だけ)。ほかは None
    /// (なにも変えずに: ふつうの道が書く)
    // [lockless]
    fn fast_append(&self, _off: Option<usize>, _buf: &[u8]) -> Option<(usize, usize)> {
        None
    }

    /// 開いたファイルを大きなロックなしで落としてよいか (file::fast_drop)。よければ、落とし終わるまで持つロック (そのあいだ、
    /// 答えは変わらない)。ext4 の、消したが使われていたもの (最後の 1 つが片づける) でないものだけ
    // [lockless]
    fn fast_release(&self) -> Option<crate::smp::FsGuard> {
        None
    }

    /// この InodeRef (rc は Rc の数) のほかにも、同じものを持っている人がいるか (開いた、写した、cwd にした)。わからなければ true。
    /// 名前を変えたあと、覚えているパスをさがすか (renamed)
    fn others(&self, _rc: usize) -> bool {
        true
    }
    /// 書ける口を close した (Linux の ext4_release_file)。ext4 だけ: 書きたしの先取りを返す。大きなロックなしでも来る
    // [lockless]
    fn write_closed(&self) {}

    fn path_cacheable(&self) -> bool {
        false
    }

    /// mode と持ち主のほかに、そのファイルシステムが許しを決める (Linux の inode_operations の permission)。None なら
    /// ふつうに mode で (cred::check)。procfs の /proc/PID/fd (自分のプロセスなら入れる) と fdinfo (ptrace で見られる人だけ)
    fn permission(&self, _m: &Meta, _cred: &crate::cred::Cred, _want: u32) -> Option<Result<(), i64>> {
        None
    }

    /// write の長さを分けずに 1 回の write_at で受けとる (Linux の simple_write_to_buffer で中身をみな読むもの:
    /// AppArmor の .load。ふつうは 64 KiB ずつ)
    fn whole_write(&self) -> bool {
        false
    }

    /// writev と pwritev の入れ物みなを 1 回の write_at で受けとる (Linux の write_iter のある /proc/sys と、kernfs の
    /// sysfs と cgroup: 1 回が 1 つの値。write だけのもの (ほかの procfs) は入れ物ごと)
    fn gathers(&self) -> bool {
        false
    }
    fn truncate(&self, len: usize) -> Result<(), i64>;
    fn readlink(&self) -> Result<String, i64>;

    fn lookup(&self, name: &str) -> Result<InodeRef, i64>;
    /// . と .. は含めない
    fn readdir(&self) -> Result<Vec<DirEntry>, i64>;
    /// Linux と同じ位置で読めるディレクトリ (ext4 の dir_index): (読む位置, 項目)。. と .. もふくめ、位置の順。
    /// 終わりの位置は i64::MAX。None ならこのディレクトリは readdir で (位置は何番めか)
    fn readdir_cookies(&self) -> Option<Result<Vec<(u64, DirEntry)>, i64>> {
        None
    }
    /// lseek の SEEK_DATA (hole が false) と SEEK_HOLE: off (ファイルの中) から先の、データか穴の始まり。
    /// None なら穴を知らないもの (全部がデータで、終わりにだけ穴)
    fn seek_data(&self, _off: u64, _hole: bool) -> Option<Result<u64, i64>> {
        None
    }
    /// Linux 6.18 の tmpfs と同じ位置で読めるもの (tmpfs) だけ: 位置 pos (. と .. のあと、2 から) から読む項目を、
    /// 読む順に f へ (その位置 (offset), 名前, ino, mode)。f が false を返したら止める。ぜんぶをコピーしないので、
    /// 大きなディレクトリでもヒープを使わない。読みながら消したり足したりしても、名前の位置は変わらない。
    /// 終わりの位置は tmpfs::DIR_OFFSET_EOD。None なら使えない (readdir を使う)
    fn readdir_offsets(&self, _pos: u64, _f: &mut dyn FnMut(u64, &str, u64, u32) -> bool) -> Option<Result<(), i64>> {
        None
    }
    fn create(&self, name: &str, mode: u32, node: NewNode) -> Result<InodeRef, i64>;
    fn link(&self, name: &str, target: &InodeRef) -> Result<(), i64>;
    fn unlink(&self, name: &str, rmdir: bool) -> Result<(), i64>;
    /// newdir は同じファイルシステムのディレクトリ
    fn rename(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64>;
    /// RENAME_EXCHANGE: old (このディレクトリの名前) と new (newdir の名前) が指すものを入れかえる (どちらもあること)。
    /// できないファイルシステムは EINVAL (Linux と同じ)
    fn exchange(&self, _old: &str, _newdir: &InodeRef, _new: &str) -> Result<(), i64> {
        Err(crate::why::inval())
    }
    /// O_TMPFILE: このディレクトリのファイルシステムに、名前のない (リンクが 0 の) ふつうのファイルを作る。
    /// 閉じたら消える。linkable なら一度だけ link で名前をつけられる (Linux の I_LINKABLE。ほかのリンクが 0 の
    /// ファイルは link できない: ENOENT)。できないファイルシステムは EOPNOTSUPP
    fn tmpfile(&self, _mode: u32, _linkable: bool) -> Result<InodeRef, i64> {
        Err(-EOPNOTSUPP)
    }

    /// fallocate (Linux の f_op->fallocate)。mode は FALLOC_FL_*。fd、範囲、mode の組、書ける口か、種類 (ふつうの
    /// ファイル) は sysfile が見てある。modified は file_modified の前半 (setuid と setgid を落とす): Linux のその
    /// ファイルシステムと同じところで呼び、時刻はファイルシステムが変える。できないものは EOPNOTSUPP
    fn fallocate(&self, _mode: u32, _off: u64, _len: u64, _modified: &dyn Fn() -> Result<(), i64>) -> Result<(), i64> {
        Err(-EOPNOTSUPP)
    }

    /// ちぎれずに書けるふつうのファイルなら (unit_min, unit_max) (Linux の FMODE_CAN_ATOMIC_WRITE と statx の
    /// STATX_WRITE_ATOMIC: ext4 の ext4_inode_can_atomic_write)
    fn atomic_unit(&self) -> Option<(u32, u32)> {
        None
    }

    /// RWF_ATOMIC で書く (atomic_unit のあるものだけ): pos (append なら終わり) へ、入れ物 segs 個 (はじめは addr) の
    /// len バイトを。Linux のそのファイルシステムの順にたしかめ、modified (setuid と setgid を落とす) を同じところで
    /// 呼び、fill で中身を写させて (さわれなければ EFAULT) 1 つの要求で書く。答えは (書いた数, 書いた位置)
    #[allow(clippy::too_many_arguments)]
    fn write_atomic(
        &self,
        _pos: u64,
        _segs: usize,
        _addr: usize,
        _len: usize,
        _direct: bool,
        _append: bool,
        _modified: &dyn Fn() -> Result<(), i64>,
        _fill: &mut dyn FnMut(&mut [u8]) -> Result<(), i64>,
    ) -> Result<(usize, u64), i64> {
        Err(-EOPNOTSUPP)
    }

    fn set_mode(&self, mode: u32) -> Result<(), i64>;
    fn set_owner(&self, uid: Option<u32>, gid: Option<u32>) -> Result<(), i64>;
    /// 作ったばかりのものの持ち主 (sysfile::own_new)。chown とちがい時刻 (ctime) は変えない: 作った時刻のまま
    /// (Linux の inode_init_owner)
    fn init_owner(&self, uid: u32, gid: u32) -> Result<(), i64> {
        self.set_owner(Some(uid), Some(gid))
    }
    fn set_mtime(&self, ns: u64) -> Result<(), i64>;
    /// struct statfs
    fn statfs(&self) -> [u8; 120];
    /// /proc/ai/fs に出す、このファイルシステムの中の様子 (JSON のオブジェクト 1 つ)。ないものは None
    fn fs_stats(&self) -> Option<String> {
        None
    }
    /// まだディスクに書いていないもの (バイト) と、いま書いているもの (/proc/meminfo の Dirty と Writeback。Linux の
    /// NR_FILE_DIRTY と NR_WRITEBACK)。ディスクに書かないもの (tmpfs など) は (0, 0)
    fn fs_dirty(&self) -> (u64, u64) {
        (0, 0)
    }
    /// ファイルの大きさの上限 (Linux の s_maxbytes。fallocate の EFBIG、sendfile の EOVERFLOW)。既定は
    /// MAX_LFS_FILESIZE (tmpfs、パイプなど)
    fn max_bytes(&self) -> u64 {
        i64::MAX as u64
    }
    /// まだディスクに書いていないものを、このファイルシステムのものみな書く (sync、syncfs)
    fn sync(&self) -> Result<(), i64> {
        Ok(())
    }
    /// このファイルの fsync (data なら fdatasync と O_DSYNC)。sync_alone のファイルシステムだけ。既定は、みな書く
    fn sync_this(&self, _data: bool) -> Result<(), i64> {
        self.sync()
    }
    /// このファイルの fsync は、このファイルシステムの sync だけで足りるか (ディスクの書きこみのキャッシュも出す ext4 と、
    /// 出すもののない tmpfs)。false なら、ほかのファイルシステムもみな書いて待つ
    fn sync_alone(&self) -> bool {
        false
    }
    /// /proc/PID/fd/N のような「魔法のリンク」: たどると、名前ではなくその fd のファイルそのもの
    /// (消えた memfd も開ける)。(パス, inode)
    fn magic_link(&self) -> Option<(String, InodeRef)> {
        None
    }
    /// リンクをたどってよいか (readlink はできても、たどるのは別の決まり: /proc/PID/map_files は CAP_SYS_ADMIN)
    fn may_follow(&self) -> Result<(), i64> {
        Ok(())
    }
    /// memfd の封 (F_GET_SEALS の F_SEAL_*)。封のないファイルは None
    fn seals(&self) -> Option<u32> {
        None
    }
    /// 封を足す (F_ADD_SEALS)
    fn add_seals(&self, _seals: u32) -> Result<(), i64> {
        Err(crate::why::inval())
    }
    /// 知らせの数と、poll で待つ印 (Linux の kernfs の on->event と kernfs_generic_poll: cgroup のファイル)。数が、開いた
    /// 口で最後に読んだときのもの (開いたばかりなら 0) とちがえば、poll は POLLPRI | POLLERR も。None は知らせのないもの
    fn poll_event(&self) -> Option<(u64, usize)> {
        None
    }
    /// 位置 off から n バイト読んだら、その口の印をいまの数にするか (Linux の kernfs_seq_show が呼ばれたか)
    fn poll_seen(&self, off: usize, _n: usize) -> bool {
        off == 0
    }
    /// 開いた (open で OpenFile を作った) / 最後の口を閉じた (Linux の f_op->open と release)。数えるもの (efivarfs) だけ
    fn opened(&self) {}
    fn released(&self) {}
    /// 装置のノードで、番号のものではなく自分のものを開く (devpts: 番号だけでは、どの組の端末かわからない)
    fn own_dev(&self) -> bool {
        false
    }
    fn open_dev(&self, _flags: u32) -> Result<crate::file::Kind, i64> {
        Err(-ENODEV)
    }
    /// このディレクトリに、ない名前のものを作ろうとしたとき、許可や砂場を見る前の答え。/proc は、引くところで ENOENT
    /// (Linux の procfs の lookup は、「ない」を覚えずに ERR_PTR(-ENOENT) を返す)
    fn no_new(&self) -> Result<(), i64> {
        Ok(())
    }
    /// 変えられない印 (Linux の S_IMMUTABLE、chattr +i): 書くために開く、書く、切りつめる、消す、名前を変える、リンク、
    /// 属性を変えるのは EPERM。ディレクトリなら中に作る・消すのも
    fn immutable(&self) -> bool {
        false
    }
    /// 足すだけの印 (Linux の S_APPEND、chattr +a): O_APPEND なしで書くために開く、O_TRUNC、切りつめる、消す、名前を
    /// 変える、リンク、属性を変えるのは EPERM。ディレクトリなら中のものを消せない (作るのはよい)
    fn append_only(&self) -> bool {
        false
    }
    /// immutable (0x10、FS_IMMUTABLE_FL) と append_only (0x20、FS_APPEND_FL) を 1 度に
    fn guard_flags(&self) -> u32 {
        (self.immutable() as u32) << 4 | (self.append_only() as u32) << 5
    }
    /// FS_IOC_GETFLAGS / FS_IOC_SETFLAGS (chattr / lsattr の FS_*_FL。Linux の fileattr_get)。持たないものは ENOTTY
    fn fs_flags(&self) -> Result<u32, i64> {
        Err(-25)
    }
    /// 印を変える (Linux の fileattr_set: 持ち主か、CAP_LINUX_IMMUTABLE かは呼ぶ側 (sysfile::fileattr_set) が見たあと)。
    /// fsx は印で表せないもの (xflags の共通でない印、extsize、projid、cowextsize) がわたされたときの projid
    fn set_fs_flags(&self, _flags: u32, _fsx: Option<u32>) -> Result<(), i64> {
        Err(-25)
    }
    /// 読んだ時刻を変える (relatime: vfs::file_accessed)。持たないものは何もしない。ctime は変えない
    fn set_atime(&self, _ns: u64) -> Result<(), i64> {
        Ok(())
    }
    /// atime を持つものは、その時刻の細かさ (ns: ext4 は 1 秒、tmpfs は 1 ns。Linux の s_time_gran)。0 は持たない
    /// (読んでも変えない)
    // [lockless]
    fn atime_gran(&self) -> u64 {
        0
    }
    /// utimensat: atime と mtime (None は変えない) と、ctime をいまに (Linux の notify_change の ATTR_CTIME)
    fn set_times(&self, atime: Option<u64>, mtime: Option<u64>) -> Result<(), i64> {
        if let Some(m) = mtime {
            self.set_mtime(m)?;
        }
        if let Some(a) = atime {
            self.set_atime(a)?;
        }
        Ok(())
    }
    /// これからすること (Soon) が読むブロックを、先にキャッシュへ。眠る (proc::io_restart)。何も変えない
    fn ready(&self, _what: Soon) {}
    // ---- 呼ぶと眠るもの (FUSE: 答えはサーバーから。fuse.rs) ----
    /// 読み書きで眠る (BKL を持ったまま RefCell を借りない道で: file::read_opt、sysfile::pread)
    fn sleeps(&self) -> bool {
        false
    }
    /// poll / select / epoll でファイルシステムに聞く (FUSE のふつうのファイルの POLL: Linux の fuse_file_poll)。聞くと
    /// 眠るので、ファイルを借りずに poll で (OpenFile::fs_poll)
    fn polls(&self) -> bool {
        false
    }
    /// いまのビット (EPOLL*)。events は聞くビット (Linux の poll_requested_events)。待つ人 (poll_waiter) がいれば、
    /// 変わったら起こすように頼む。既定は DEFAULT_POLLMASK (IN、OUT、RDNORM、WRNORM)
    fn poll(&self, _events: u32) -> u32 {
        0x145
    }
    /// poll で待つ人を足す・減らす (Linux の poll_wait で入れたもの。waitqueue_active: PollWaiter で)
    fn poll_waiter(&self, _on: bool) {}
    /// 起こされるときの印 (proc::poll_wake) と、起こされた回数
    fn poll_wakes(&self) -> Option<(usize, u64)> {
        None
    }
    /// pwrite できない (Linux の seq_open は FMODE_PWRITE を消す: ESPIPE)
    fn no_pwrite(&self) -> bool {
        false
    }
    /// open で開いた口ごとの inode を作る (Linux の f_op->open: FUSE の OPEN と fh)。None はそのまま
    fn open_file(&self, _flags: u32) -> Option<Result<InodeRef, i64>> {
        None
    }
    /// 覚えていても、ファイルシステムに聞きなおして引く (Linux の d_revalidate の LOOKUP_EXCL (O_CREAT と O_EXCL) と
    /// LOOKUP_RENAME_TARGET (rename の行き先): FUSE は覚えた名前でも LOOKUP する)
    fn lookup_fresh(&self, name: &str) -> Result<InodeRef, i64> {
        self.lookup(name)
    }
    /// O_CREAT で、ふつうのファイルを作ってそのまま開く (Linux の i_op->atomic_open: FUSE の CREATE)。(作ったもの、開いた口
    /// ごとの inode)。None なら create してから open_file で
    fn create_open(&self, _name: &str, _mode: u32, _flags: u32) -> Option<Result<(InodeRef, InodeRef), i64>> {
        None
    }
    /// 作ったものの持ち主をファイルシステムが決める (FUSE: サーバーが要求の uid と gid で。Linux の fuse は inode_init_owner
    /// を使わない)。true なら作ったあとで持ち主を直さない (sysfile::own_new)
    fn owns_new(&self) -> bool {
        false
    }
    /// close のたびに (Linux の f_op->flush: FUSE の FLUSH)。答えが close の答え
    fn flush(&self) -> Result<(), i64> {
        Ok(())
    }
    /// stat の前に属性を新しくする (Linux の i_op->getattr: FUSE の GETATTR)
    fn getattr(&self) -> Result<(), i64> {
        Ok(())
    }
    /// stat の st_blksize
    fn blksize(&self) -> u32 {
        4096
    }
    /// access(2) と chdir の許し (Linux の FUSE の ACCESS)。None はふつうに mode で
    fn access(&self, _mask: u32) -> Option<Result<(), i64>> {
        None
    }
    /// getdents64 を自分で (pos から max バイトまで linux_dirent64 を out に。答えは次の位置)。None はふつうに readdir で
    fn getdents(&self, _pos: u64, _max: usize, _out: &mut Vec<u8>) -> Option<Result<u64, i64>> {
        None
    }
    /// ioctl を自分で (Linux の f_op->unlocked_ioctl: FUSE の IOCTL)。None はふつうに
    fn ioctl(&self, _cmd: u64, _arg: usize) -> Option<Result<i64, i64>> {
        None
    }
    /// FIBMAP: ファイルの block (ファイルシステムのブロックの大きさで) の装置の上のブロック (Linux の a_ops->bmap: FUSE は
    /// BMAP)。None は bmap を持たない (EINVAL)
    fn bmap(&self, _block: u64) -> Option<Result<u64, i64>> {
        None
    }
    /// getxattr(2) を size のまま聞く ((全体の大きさ, 中身))。None はふつうに getxattr で
    fn getxattr_sized(&self, _name: &str, _size: usize) -> Option<Result<(usize, Vec<u8>), i64>> {
        None
    }
    /// listxattr(2) を size のまま聞く ((全体の大きさ, 0 で区切った名前))。None はふつうに listxattr で
    fn listxattr_sized(&self, _size: usize) -> Option<Result<(usize, Vec<u8>), i64>> {
        None
    }
    /// statfs(2) と fstatfs(2) (失敗するもの: FUSE の STATFS)。statfs は失敗しないもの (mountinfo、statx も見る)
    fn try_statfs(&self) -> Result<[u8; 120], i64> {
        Ok(self.statfs())
    }
    /// マウントがどの名前空間からもなくなった (Linux の kill_sb: FUSE はつながりを切る)
    fn unmounted(&self) {}
    /// もう書かない (読むだけにした、電源を切る): みな書いて、きれいに止めた印をつける (ext4: extfs の settle)
    fn settle(&self) {}
    /// umount2 の MNT_FORCE: 外せるかを見る前に (Linux の umount_begin: FUSE はつながりを切り、答えを待つ人を起こす)
    fn umount_begin(&self) {}
}

/// これからするもの (Inode::ready)。書きかえる操作の中はひとつづきで、途中では眠れないので、要るブロックは先に、許しを
/// 見るより前に (見てから眠ると、そのあいだに変わる) 読んでおく
#[derive(Clone, Copy)]
pub enum Soon<'a> {
    /// このディレクトリの中の name を引いて、その inode を書く
    Look(&'a str),
    /// name を作る (dir ならディレクトリか、ブロックのいるもの)
    Create(&'a str, bool),
    /// name を消す
    Remove(&'a str),
    /// name を、もうある inode の名前にする (あれば上書き: rename の行き先)
    Replace(&'a str),
    /// 一覧を読む
    List,
    /// いまの位置から len バイト読む (ページで持たないもの: 写したところのフォルト)
    Read(usize, usize),
    /// inode を書く (chmod、chown、時刻)
    Attr,
    /// いまの位置 (None なら終わり) から len バイト書く
    Write(Option<usize>, usize),
    /// len バイトに切りつめるか、伸ばす
    Truncate(usize),
    /// いまの位置から len バイトに穴をあけるか、0 にする
    Punch(usize, usize),
    /// 拡張属性を引く (true なら変える)
    Xattr(bool),
}

/// カーネルの中だけの戻り値: ディスクを眠って待つあいだにファイルシステムが書きかえられたので、読みを
/// 頭からやりなおす (extfs の with_block → file::read_sleepable がやりなおす。ユーザーには返さない)
pub const ERETRY: i64 = 512;

/// write / pwrite / sendfile で off から len 書いてよいか (memfd の封)。
/// 共有の写像の書き戻しはここを通らない (Linux でも F_SEAL_FUTURE_WRITE の前の写像は書ける)
/// poll で待つ人 (Inode::poll_waiter: Linux の poll_wait で wait queue に入れたもの)。落とすと外す。inode は弱い参照で
/// 持つ (epoll の登録が、閉じたファイルの RELEASE を止めないように)
pub struct PollWaiter(alloc::rc::Weak<dyn Inode>);

impl PollWaiter {
    pub fn new(i: &InodeRef) -> Self {
        i.poll_waiter(true);
        PollWaiter(Rc::downgrade(i))
    }
}

impl Drop for PollWaiter {
    fn drop(&mut self) {
        if let Some(i) = self.0.upgrade() {
            i.poll_waiter(false);
        }
    }
}

pub fn write_sealed(ino: &InodeRef, off: usize, len: usize) -> Result<(), i64> {
    const F_SEAL_GROW: u32 = 4;
    const F_SEAL_WRITE: u32 = 8;
    const F_SEAL_FUTURE_WRITE: u32 = 0x10;
    let Some(s) = ino.seals() else { return Ok(()) };
    if len > 0 && s & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0 {
        return Err(-EPERM);
    }
    if s & F_SEAL_GROW != 0 && off + len > ino.meta().size as usize {
        return Err(-EPERM);
    }
    Ok(())
}

/// RLIMIT_FSIZE をこえた: 自分のスレッドに SIGXFSZ を送って EFBIG (Linux の send_sig(SIGXFSZ, current, 0): SI_USER で自分から)
fn fsize_exceeded() -> i64 {
    let p = crate::proc::current();
    let info = crate::signal::SigInfo { code: crate::signal::SI_USER, pid: crate::ns::local_or_0(p.tgid), uid: crate::ns::show_uid(p.cred.uid), ..crate::signal::SigInfo::ZERO };
    crate::signal::send_thread(p, crate::signal::SIGXFSZ, info);
    -27
}

/// RLIMIT_FSIZE とファイルの大きさの上限 (Linux の generic_write_check_limits): ふつうのファイルの off から len バイト書くとき、
/// 書ける長さ (上限まで)。RLIMIT_FSIZE から先なら SIGXFSZ を送って EFBIG、max_bytes から先も EFBIG
pub fn fsize_write(ino: &InodeRef, off: usize, len: usize) -> Result<usize, i64> {
    if len == 0 || ino.meta().mode & S_IFMT != S_IFREG {
        return Ok(len);
    }
    let len = fsize_limit(off, len)?;
    match ino.max_bytes().saturating_sub(off as u64) {
        0 => Err(-27),
        room => Ok(len.min(room.min(usize::MAX as u64) as usize)),
    }
}

/// fsize_write の上限のところ (ふつうのファイルへ、off から len バイト: ファイルシステムがロックの中で決めた位置で)
pub fn fsize_limit(off: usize, len: usize) -> Result<usize, i64> {
    let lim = crate::proc::rlimit(crate::proc::current(), crate::proc::RLIMIT_FSIZE)[0];
    if lim == crate::proc::RLIM_INFINITY || len == 0 {
        return Ok(len);
    }
    if off as u64 >= lim {
        return Err(fsize_exceeded());
    }
    Ok(len.min((lim - off as u64) as usize))
}

/// RLIMIT_FSIZE (Linux の inode_newsize_ok): ファイルを size まで伸ばす (切りつめ、fallocate) なら、上限をこえないか
/// (こえれば SIGXFSZ を送って EFBIG)
pub fn fsize_grow(ino: &InodeRef, size: u64) -> Result<(), i64> {
    let lim = crate::proc::rlimit(crate::proc::current(), crate::proc::RLIMIT_FSIZE)[0];
    if lim != crate::proc::RLIM_INFINITY && size > ino.meta().size && size > lim {
        return Err(fsize_exceeded());
    }
    if size > ino.max_bytes() && size > ino.meta().size {
        return Err(-27);
    }
    Ok(())
}

/// ふつうのファイルを書く・切りつめるときに setuid と setgid を落とす (Linux の file_remove_privs と do_truncate)。
/// root (CAP_FSETID) はそのまま。setuid はいつも、setgid はグループが実行できるか、書く人がそのグループでないとき
/// (グループの x のない setgid は、昔の強制ロックのしるし)
pub fn drop_privs(ino: &InodeRef) -> Result<(), i64> {
    drop_privs_once(ino, false)
}

/// drop_privs を、何も借りていないところから: 読むものは先に、眠って読む (Soon::Xattr)
pub fn drop_privs_first(ino: &InodeRef) -> Result<(), i64> {
    drop_privs_once(ino, true)
}

fn drop_privs_once(ino: &InodeRef, sleep: bool) -> Result<(), i64> {
    use crate::cred::{S_ISGID, S_ISUID};
    let m = ino.meta();
    if m.mode & S_IFMT != S_IFREG {
        return Ok(());
    }
    // ファイルの capability は、だれが書いても消える (Linux の file_remove_privs の security_inode_need_killpriv)
    if ino.may_have_xattrs() {
        if sleep {
            ino.ready(Soon::Xattr(false));
        }
        kill_fcaps(ino)?;
    }
    if m.mode & (S_ISUID | S_ISGID) == 0 {
        return Ok(());
    }
    let c = crate::cred::current();
    let mut kill = m.mode & S_ISUID;
    if m.mode & S_ISGID != 0 && (m.mode & 0o010 != 0 || !(c.in_group(m.gid) || c.capable(crate::cred::CAP_FSETID))) {
        kill |= S_ISGID;
    }
    if kill == 0 || c.capable(crate::cred::CAP_FSETID) {
        return Ok(());
    }
    ino.set_mode(m.mode & 0o7777 & !kill)
}

/// ファイルの capability (security.capability) を消す (Linux の cap_inode_killpriv: 書く、切りつめる、chown で)
pub fn kill_fcaps(ino: &InodeRef) -> Result<(), i64> {
    const ENODATA: i64 = 61;
    if !ino.may_have_xattrs() {
        return Ok(());
    }
    // あるかは大きさだけ聞く (Linux の cap_inode_need_killpriv: __vfs_getxattr(..., NULL, 0) > 0)
    let has = match ino.getxattr_sized(crate::cred::FCAPS, 0) {
        Some(r) => matches!(r, Ok((n, _)) if n > 0),
        None => ino.getxattr(crate::cred::FCAPS).is_ok(),
    };
    if has {
        match ino.setxattr(crate::cred::FCAPS, None, 0) {
            Ok(()) => {}
            Err(e) if e == -ENODATA => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

static ROOT: Bkl<Option<InodeRef>> = Bkl::new(None);
/// ルートの (もと, 種類) (/proc/mounts の 1 行目)
static ROOT_INFO: Bkl<(String, String)> = Bkl::new((String::new(), String::new()));
static NEXT_FS: Bkl<usize> = Bkl::new(0);

pub fn new_fs_id() -> usize {
    *NEXT_FS.get() += 1;
    *NEXT_FS.get()
}

// ---- ファイルシステムごとの dev (stat の st_dev、statx の stx_dev、mountinfo の major:minor) ----
// 前はどのファイルシステムも st_dev = 1 で、cp や tar が (dev, ino) で、ちがうファイルシステムの同じ番号のものを同じ
// ファイルとみなすことがあった。ブロックデバイスの上のもの (ext4、vfat) はその番号 (set_fs_dev)、ほかは Linux の名前の
// ないもの (get_anon_bdev) と同じく major 0 で、minor はファイルシステムの番号から。読むのは大きなロックなしでも

/// ブロックデバイスの上のファイルシステム: 番号 << 32 | major << 20 | minor (0 は空き)。はじめの FS_DEVS こを使う
static FS_DEV: [core::sync::atomic::AtomicU64; 256] = [const { core::sync::atomic::AtomicU64::new(0) }; 256];
static FS_DEVS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// 名前のないファイルシステムの minor は ANON_MINOR + ファイルシステムの番号 (下の 4 つの中のもののあと)
const ANON_MINOR: u32 = 32;
/// ファイルシステムを持たない中のもの (Linux の中のマウント) の dev: ソケット、パイプ、anon_inode、pidfd
pub const SOCK_DEV: (u32, u32) = (0, 8);
pub const PIPE_DEV: (u32, u32) = (0, 14);
pub const ANON_DEV: (u32, u32) = (0, 15);
pub const PIDFS_DEV: (u32, u32) = (0, 16);
/// それらのマウントの番号 (fdinfo の mnt_id。mountinfo には出ない: Linux の MNT_INTERNAL)
pub const SOCK_MNT: u64 = 1;
pub const PIPE_MNT: u64 = 2;
pub const ANON_MNT: u64 = 3;
pub const PIDFS_MNT: u64 = 4;

/// ブロックデバイスの上のファイルシステムの番号 (ext4 と vfat がマウントのときに)。同じ装置の前のもの (もう外した) は入れかえる
pub fn set_fs_dev(fs: usize, major: u32, minor: u32) {
    use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
    let dev = (major << 20 | (minor & 0xfffff)) as u64;
    let n = FS_DEVS.load(Acquire);
    let k = FS_DEV[..n].iter().position(|a| a.load(Relaxed) as u32 as u64 == dev).unwrap_or(n);
    if let Some(a) = FS_DEV.get(k) {
        a.store((fs as u64) << 32 | dev, Release);
        FS_DEVS.store(n.max(k + 1), Release);
    }
}

/// ファイルシステム fs (InodeRef::id の .0) の (major, minor)
// [lockless]
pub fn fs_dev(fs: usize) -> (u32, u32) {
    use core::sync::atomic::Ordering::{Acquire, Relaxed};
    let n = FS_DEVS.load(Acquire);
    match FS_DEV[..n].iter().map(|a| a.load(Relaxed)).find(|v| (v >> 32) as usize == fs) {
        None => (0, ANON_MINOR + fs as u32),
        Some(v) => ((v as u32) >> 20, v as u32 & 0xfffff),
    }
}

/// statfs(2) の答え (Inode::try_statfs)。f_fsid を持たないファイルシステムは、デバイスの番号から (Linux の simple_statfs
/// などの u64_to_fsid(huge_encode_dev(s_dev)): proc、sysfs、cgroup2、vfat ほか)。FUSE は 0 のまま (Linux と同じ)
pub fn statfs(ino: &InodeRef) -> Result<[u8; 120], i64> {
    const FUSE_SUPER_MAGIC: u64 = 0x6573_5546;
    let mut b = ino.try_statfs()?;
    let magic = u64::from_le_bytes(b[0..8].try_into().unwrap());
    if b[56..64] == [0; 8] && magic != FUSE_SUPER_MAGIC {
        b[56..64].copy_from_slice(&encode_dev(fs_dev(ino.id().0)).to_le_bytes());
    }
    Ok(b)
}

/// (major, minor) を stat の st_dev の形に (Linux の new_encode_dev。glibc の makedev と同じ)
// [lockless]
pub fn encode_dev(d: (u32, u32)) -> u64 {
    let (ma, mi) = (d.0 as u64, d.1 as u64);
    (mi & 0xff) | (ma << 8) | ((mi & !0xff) << 12)
}

/// stat の st_dev の形を (major, minor) に
// [lockless]
pub fn decode_dev(d: u64) -> (u32, u32) {
    ((((d >> 32) & 0xffff_f000) | ((d >> 8) & 0xfff)) as u32, (((d >> 12) & 0xffff_ff00) | (d & 0xff)) as u32)
}

/// ファイルシステム fs のものの st_dev
// [lockless]
pub fn st_dev(fs: usize) -> u64 {
    encode_dev(fs_dev(fs))
}

pub fn set_root(r: InodeRef, source: &str, fstype: &str) {
    *ROOT.get() = Some(r);
    *ROOT_INFO.get() = (source.into(), fstype.into());
    mounts_changed(&init_mnt());
}

/// いまのプロセスの namespace の根 (pivot_root で入れかえたもの。なければはじめからのルート)
pub fn root() -> InodeRef {
    crate::proc::current_mnt().map_or_else(first, |ns| root_of(&ns))
}

/// はじめからのルート
fn first() -> InodeRef {
    ROOT.get().clone().expect("no root filesystem")
}

/// ns の根のマウントの根
fn root_of(ns: &MountNs) -> InodeRef {
    ns.top.borrow().as_ref().map(|m| m.root.clone()).unwrap_or_else(first)
}

// ---- マウント表と、マウントの namespace ----
// マウントは「ディレクトリ (id) の上に、ほかの根をかぶせる」こと。表は namespace ごと (CLONE_NEWNS で写す)。
// パスをたどるとき (cross)、いまのプロセスの表を見る。プロセスがいない (起動中) ならはじめの表

#[derive(Clone)]
pub struct Mount {
    /// マウントの番号 (mountinfo、statx の stx_mnt_id、fdinfo の mnt_id。namespace を写すと新しい番号)
    id: u32,
    /// マウント先 (ディレクトリかファイル) の id と、それを持っていること (Linux の mountpoint の dentry: 番号がほかのものに
    /// 使いまわされず、大きなロックなしの unlink (ExtFs::fast_unlink) は、だれかの持っているものを消さない)
    at: (usize, u64),
    on: Option<InodeRef>,
    root: InodeRef,
    /// root がそのファイルシステムのどこか (mountinfo の 4 つめ。bind マウントでなければ "/")
    root_path: String,
    /// もと (bind マウントは、もとのファイルシステムのもの: Linux と同じ)
    source: String,
    /// マウント先のパス (先頭 / なし。/proc/mounts 用)
    target: String,
    fstype: String,
    /// 読むだけ (MS_RDONLY): この下では作る・消す・書くは EROFS
    ro: bool,
    /// ほかのマウントの印 (Linux の MOUNT_ATTR_*: ATTR_NOSUID など。読むだけは ro に)
    attrs: u32,
    /// 外せない印 (Linux の MNT_LOCK_*: 特権のない人が写したマウントの namespace へ、外から受けついだもの: lock_attrs)。
    /// ATTR_ATIME があれば atime のしかたも変えられない
    locked: u32,
    /// 同じところに重ねた、この番号のマウントの下にかくれているもの (pivot_root(".", "."): 新しい根の下のもの。もとの根が
    /// 同じ名前にかぶさっているので、パスでは見分けられない)。なければ 0
    below: u32,
}

impl Mount {
    /// いまの印をみな外せなくする (Linux の lock_mnt_tree)
    fn lock_attrs(&mut self) {
        self.locked |= self.attrs & (ATTR_NOSUID | ATTR_NODEV | ATTR_NOEXEC) | if self.ro { ATTR_RDONLY } else { 0 } | ATTR_ATIME;
    }

    /// 印を attrs (ATTR_RDONLY も) に。外せない印が外れるなら EPERM (Linux の can_change_locked_flags)
    fn set_attrs(&mut self, attrs: u32) -> Result<(), i64> {
        const ATIME: u32 = ATTR_ATIME | ATTR_NODIRATIME;
        let keep = self.locked & !ATTR_ATIME;
        if attrs & keep != keep || (self.locked & ATTR_ATIME != 0 && (attrs ^ self.attrs) & ATIME != 0) {
            return Err(-crate::cred::EPERM);
        }
        self.ro = attrs & ATTR_RDONLY != 0;
        self.attrs = attrs & !ATTR_RDONLY;
        note_attrs(self.attrs, &self.root);
        Ok(())
    }
}

/// マウントの印 (mount_setattr と fsmount の MOUNT_ATTR_* と同じ値。mount(2) の MS_* はここへ写す)
pub const ATTR_RDONLY: u32 = 0x1;
pub const ATTR_NOSUID: u32 = 0x2;
pub const ATTR_NODEV: u32 = 0x4;
pub const ATTR_NOEXEC: u32 = 0x8;
/// atime のしかた (ATTR_ATIME の中の値: 0 は relatime)
pub const ATTR_ATIME: u32 = 0x70;
pub const ATTR_NOATIME: u32 = 0x10;
pub const ATTR_STRICTATIME: u32 = 0x20;
pub const ATTR_NODIRATIME: u32 = 0x80;
pub const ATTR_NOSYMFOLLOW: u32 = 0x20_0000;

/// mountinfo のマウントの印 (Linux の show_mnt_opts と同じ順: rw/ro、nosuid、nodev、noexec、noatime、nodiratime、
/// relatime、nosymfollow)
fn mnt_opts(ro: bool, attrs: u32) -> String {
    let mut s = String::from(if ro { "ro" } else { "rw" });
    for (bit, name) in [(ATTR_NOSUID, ",nosuid"), (ATTR_NODEV, ",nodev"), (ATTR_NOEXEC, ",noexec")] {
        if attrs & bit != 0 {
            s.push_str(name);
        }
    }
    if attrs & ATTR_ATIME == ATTR_NOATIME {
        s.push_str(",noatime");
    }
    if attrs & ATTR_NODIRATIME != 0 {
        s.push_str(",nodiratime");
    }
    if attrs & ATTR_ATIME == 0 {
        s.push_str(",relatime");
    }
    if attrs & ATTR_NOSYMFOLLOW != 0 {
        s.push_str(",nosymfollow");
    }
    s
}

/// 読むだけにしたファイルシステム (Linux の SB_RDONLY: fspick と fsconfig の RECONFIGURE、fsopen の ro)。ファイルシステムの
/// 番号 (InodeRef::id().0)。そのファイルシステムのどのマウントからも書けない
static SB_RO: Bkl<alloc::collections::BTreeSet<usize>> = Bkl::new(alloc::collections::BTreeSet::new());

/// ファイルシステムごとのオプションの文字 (Linux の s_op->show_options: それぞれ "," から。tmpfs::Options が置く)。
/// mountinfo の終わりの欄、/proc/mounts、statmount の MNT_OPTS と OPT_ARRAY
static FS_OPTS: Bkl<alloc::collections::BTreeMap<usize, String>> = Bkl::new(alloc::collections::BTreeMap::new());

pub fn set_fs_opts(fs: usize, s: String) {
    if s.is_empty() {
        FS_OPTS.get().remove(&fs);
    } else {
        FS_OPTS.get().insert(fs, s);
    }
}

pub fn fs_opts(fs: usize) -> String {
    FS_OPTS.get().get(&fs).cloned().unwrap_or_default()
}

/// 自分のマウントの namespace の中で作ったファイルシステムの、(ユーザーの namespace の番号 (Linux の sb->s_user_ns)、マウント
/// の namespace の番号、特権のない人が作ったか)。マウントごとに新しくできる tmpfs、devpts、FUSE が置く。ここにないものは、
/// はじめのところのもの
static FS_OWNER: Bkl<alloc::collections::BTreeMap<usize, (u64, u64, bool)>> = Bkl::new(alloc::collections::BTreeMap::new());

/// いまのプロセスが、外の (はじめのユーザーの namespace の) CAP_SYS_ADMIN を持つか。ユーザーの namespace の中の root と、
/// no_new_privs で自分のマウントの namespace を持っただけの人 (sysfile::may_mount) は持たない
fn global_admin() -> bool {
    crate::proc::try_current().is_none_or(|p| p.cred.ns.user.is_none() && p.cred.capable_noaudit(crate::cred::CAP_SYS_ADMIN))
}

/// いまのプロセスが、新しいファイルシステム fs を作った
pub fn set_fs_owner(fs: usize) {
    let (c, admin) = (crate::cred::current(), global_admin());
    if c.ns.mnt.is_some() || !admin {
        FS_OWNER.get().insert(fs, (c.ns.user_id(), c.ns.mnt_id(), !admin));
    }
}

/// path (たどったあと) の装置のノード ino を開いてよいか (Linux の may_open_dev): nodev のマウントのものと、特権のない人が
/// 作ったファイルシステムのもの (SB_I_NODEV: マウントの印を変えても bind しても開けない) はだめ。FUSE の中の装置の番号は
/// サーバーの言うままなので、開けると生のディスクが読み書きできてしまう。devpts の端末は、カーネルが作ったものなのでよい
pub fn may_open_dev(path: &str, ino: &InodeRef) -> bool {
    mount_flags(path) & ATTR_NODEV == 0 && (ino.own_dev() || !FS_OWNER.get().get(&ino.id().0).is_some_and(|o| o.2))
}

/// path (たどったあと) のプログラム ino の setuid / setgid のビットとファイルの capability を見てよいか (Linux の
/// mnt_may_suid): nosuid のマウントのものと、特権のない人が作ったファイルシステムのもの (作った人のユーザーの namespace の
/// 中と、その内でなら、よい) はだめ
pub fn may_suid(path: &str, ino: &InodeRef) -> bool {
    // ほかの namespace のものは、いつもだめ (mnt_may_suid の check_mnt)
    check_mnt(path).is_ok()
        && mount_flags(path) & ATTR_NOSUID == 0
        && match FS_OWNER.get().get(&ino.id().0) {
            Some(&(user, _, true)) => user != crate::ns::INIT_USER && crate::ns::in_userns(crate::cred::current(), user),
            _ => true,
        }
}

/// いまのプロセスが、ファイルシステム fs をまるごと変えてよいか (Linux の ns_capable(sb->s_user_ns, CAP_SYS_ADMIN))。
/// ユーザーの namespace の中からは、そこで作ったものだけ: 外のものを読むだけにすると、外のみなが書けなくなる。no_new_privs で
/// 作ったマウントの namespace (may_mount) からも、そこで作ったものだけ
pub fn may_change_sb(fs: usize) -> bool {
    let c = crate::cred::current();
    let (user, mnt, _) = FS_OWNER.get().get(&fs).copied().unwrap_or((crate::ns::INIT_USER, crate::ns::INIT_MNT, false));
    c.ns.mnt.as_ref().is_some_and(|m| m.id == mnt && m.own.lent(c)) || crate::ns::ns_capable(c, user, crate::cred::CAP_SYS_ADMIN)
}

/// ファイルシステムが読むだけか (Linux の sb_rdonly)
pub fn sb_ro(fs: usize) -> bool {
    SB_RO.get().contains(&fs)
}

pub struct MountNs {
    pub id: u64,
    /// 開いたものが持つ名札 (はじめの namespace はなくならないので None)
    home: Option<alloc::sync::Arc<Home>>,
    /// 持ち主 (その中の root がマウントしてよい)
    pub own: crate::ns::Own,
    /// ルート (/) のマウントの番号
    root_id: core::cell::Cell<u32>,
    /// pivot_root でルートにしたマウント (根、もと、種類。target は ""、at は使わない)。None ははじめからのルート (ROOT)
    top: crate::cell::RefCell<Option<Mount>>,
    list: crate::cell::RefCell<Vec<Mount>>,
    /// 大きなロックなしの道が見るもの (None は INIT_VIEW)。list を変えたら mounts_changed
    view: Option<alloc::boxed::Box<View>>,
}

impl MountNs {
    // [lockless]
    fn view(&self) -> &View {
        self.view.as_deref().unwrap_or(&INIT_VIEW)
    }

    pub fn home(&self) -> Option<alloc::sync::Arc<Home>> {
        self.home.clone()
    }
}

/// なくなるとき、ここで開いたものを持つ人がまだいれば、マウントの印だけのこす (Linux は開いたものがマウントを持つので、
/// namespace がなくなっても読むだけや nosuid はそのまま)
impl Drop for MountNs {
    fn drop(&mut self) {
        let Some(h) = &self.home else { return };
        h.bury(|| {
            let l = self.list.borrow();
            let root = match &*self.top.borrow() {
                Some(t) => (t.root.id().0, t.root_path.clone(), t.ro, t.attrs),
                None => (ROOT.get().as_ref().map_or(0, |r| r.id().0), "/".into(), false, 0),
            };
            let mut v = alloc::vec![Stone { target: String::new(), id: self.root_id.get(), ro: root.2, attrs: root.3, fs: root.0, root_path: root.1 }];
            v.extend(l.iter().map(|m| Stone { target: m.target.clone(), id: m.id, ro: m.ro, attrs: m.attrs, fs: m.root.id().0, root_path: m.root_path.clone() }));
            v
        });
    }
}

/// マウントの番号 (Linux の mnt_id。中のもの (SOCK_MNT ...) のあと、21 から。aios は使いまわさない)
static NEXT_MNT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(21);

fn new_mnt_id() -> u32 {
    NEXT_MNT.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

/// statx の STATX_MNT_ID_UNIQUE の番号 (Linux は 2^31 + 1 から: MNT_UNIQUE_ID_OFFSET)
// [lockless]
pub fn unique_mnt_id(id: u64) -> u64 {
    (1u64 << 31) + id
}

static INIT_MNT: Bkl<Option<Rc<MountNs>>> = Bkl::new(None);
/// 生きている表 (sync で全部を書き出すため)
static ALL_MNT: Bkl<Vec<alloc::rc::Weak<MountNs>>> = Bkl::new(Vec::new());

fn init_mnt() -> Rc<MountNs> {
    (*INIT_MNT.get())
        .get_or_insert_with(|| {
            Rc::new(MountNs {
                id: crate::ns::INIT_MNT,
                home: None,
                own: crate::ns::Own::INIT,
                root_id: core::cell::Cell::new(new_mnt_id()),
                top: crate::cell::RefCell::new(None),
                list: crate::cell::RefCell::new(Vec::new()),
                view: None,
            })
        })
        .clone()
}

/// いまのプロセスのマウント表
fn current_mnt() -> Rc<MountNs> {
    crate::proc::current_mnt().unwrap_or_else(init_mnt)
}

/// いまのプロセスのマウントの namespace (statmount と listmount)
pub fn this_mnt_ns() -> Rc<MountNs> {
    current_mnt()
}

/// はじめのマウントの namespace (nsfs の Which::Mnt(None))
pub fn init_mnt_ns() -> Rc<MountNs> {
    init_mnt()
}

/// ns_id (Linux の ns->ns_id: ns::ns_id) のマウントの namespace (statmount と listmount の mnt_ns_id)。生きているものだけ
pub fn mnt_ns_by_id(id: u64) -> Option<Rc<MountNs>> {
    let init = init_mnt();
    if crate::ns::ns_id(init.id) == id {
        return Some(init);
    }
    ALL_MNT.get().iter().filter_map(|w| w.upgrade()).find(|n| crate::ns::ns_id(n.id) == id)
}

/// statmount と listmount が見るマウント (Linux の struct mount の見えるところ)
pub struct MountView {
    /// マウントの番号 (mountinfo の 1 つめ。unique_mnt_id で 64 ビットの番号)
    pub id: u32,
    /// 親の番号 (mountinfo の 2 つめ。根は自分)
    pub parent: u32,
    pub root: InodeRef,
    /// root がそのファイルシステムのどこか ("/" か bind の "/d")
    pub root_path: String,
    /// マウント先 (先頭 / なし。根は "")
    pub target: String,
    pub source: String,
    pub fstype: String,
    /// マウントの読むだけ (MNT_READONLY)
    pub ro: bool,
    pub attrs: u32,
}

/// ns のマウントを、根のマウントから表の順に (mountinfo と同じもの)
pub fn mount_views(ns: &Rc<MountNs>) -> Vec<MountView> {
    let l = ns.list.borrow();
    let rid = ns.root_id.get();
    let mut v = Vec::with_capacity(l.len() + 1);
    let root = match &*ns.top.borrow() {
        Some(t) => MountView { id: rid, parent: rid, root: t.root.clone(), root_path: t.root_path.clone(), target: String::new(), source: t.source.clone(), fstype: t.fstype.clone(), ro: t.ro, attrs: t.attrs },
        None => {
            let (source, fstype) = ROOT_INFO.get().clone();
            MountView { id: rid, parent: rid, root: ROOT.get().clone().expect("no root filesystem"), root_path: "/".into(), target: String::new(), source, fstype, ro: false, attrs: 0 }
        }
    };
    v.push(root);
    for (i, m) in l.iter().enumerate() {
        let parent = containing(&l, &m.target, i).map_or(rid, |j| l[j].id);
        v.push(MountView { id: m.id, parent, root: m.root.clone(), root_path: m.root_path.clone(), target: m.target.clone(), source: m.source.clone(), fstype: m.fstype.clone(), ro: m.ro, attrs: m.attrs });
    }
    v
}

/// ファイルシステム fs が読むだけか (Linux の SB_RDONLY: statmount の sb_flags)
pub fn sb_readonly(fs: usize) -> bool {
    sb_ro(fs)
}

/// いまの表を写した新しい namespace (unshare / clone の CLONE_NEWNS)。写したマウントは新しい番号 (Linux の copy_tree)。
/// 持ち主のユーザーの namespace がもとの表とちがうか、特権のない人 (no_new_privs) が作るなら、受けついだマウントの nodev、
/// nosuid、noexec、読むだけ、atime は、中では外せない (Linux の copy_mnt_ns の lock_mnt_tree)。empty なら根のマウントだけ
/// (UNSHARE_EMPTY_MNTNS)。その根は、いつも nullfs: Linux の起動のときの namespace の根は nullfs で、見えているルートはその上に
/// かぶさったもの
pub fn new_mnt_ns(id: u64, own: crate::ns::Own, empty: bool) -> Rc<MountNs> {
    let from = current_mnt();
    let lock = own.id() != from.own.id() || !global_admin();
    // 根のマウントから番号をつける (Linux の copy_tree: 根がいちばん小さい。listmount は番号の順)
    let root_id = new_mnt_id();
    let mut list = from.list.borrow().clone();
    if empty {
        list.clear();
    }
    let old: Vec<u32> = list.iter().map(|m| m.id).collect();
    for m in list.iter_mut() {
        m.id = new_mnt_id();
        if lock {
            m.lock_attrs();
        }
    }
    for i in 0..list.len() {
        list[i].below = old.iter().position(|&o| o == list[i].below).map_or(0, |k| list[k].id);
    }
    // 起動のときの中のマウント (vfs_kern_mount) なので、relatime の印もない
    let null = || Mount { id: root_id, at: (0, 0), on: None, root: crate::nullfs::root(), root_path: "/".into(), source: "nullfs".into(), target: String::new(), fstype: "nullfs".into(), ro: false, attrs: ATTR_STRICTATIME, locked: 0, below: 0 };
    let top = if empty { Some(null()) } else { from.top.borrow().clone() }.map(|mut m| {
        m.id = root_id;
        if lock {
            m.lock_attrs();
        }
        m
    });
    let view = alloc::boxed::Box::new(View::new());
    view.refresh(&list);
    let n = Rc::new(MountNs { id, home: Some(Home::new(id)), own, root_id: core::cell::Cell::new(root_id), top: crate::cell::RefCell::new(top), list: crate::cell::RefCell::new(list), view: Some(view) });
    let all = ALL_MNT.get();
    all.retain(|w| w.strong_count() > 0);
    all.push(Rc::downgrade(&n));
    n
}

/// マウントするときに根を作るもの
#[derive(Clone, Copy)]
enum FsMount {
    /// 装置のないもの: data は mount(2) のオプションの文字 (cgroup2 の nsdelegate など。見ないものは捨てる)
    Nodev(fn(&str) -> Result<InodeRef, i64>),
    /// ブロック装置の上のもの (Linux の FS_REQUIRES_DEV: fuseblk): もと (mount(2) の source。なければ None)、data、
    /// 読むだけか
    Dev(fn(Option<&str>, &str, bool) -> Result<InodeRef, i64>),
}

/// ファイルシステムの種類 (Linux の file_system_type と register_filesystem: proc、sysfs、securityfs、efivarfs、
/// cgroup、cgroup2、fuse、fuseblk ...)。main.rs が起動のときに置く (mount(2) と起動のときの /proc や /sys がここを引く)
static FILESYSTEMS: crate::spinlock::SpinLock<alloc::vec::Vec<(&'static str, FsMount)>> = crate::spinlock::SpinLock::new(alloc::vec::Vec::new());

pub fn register_filesystem(name: &'static str, mount: fn(&str) -> Result<InodeRef, i64>) {
    FILESYSTEMS.lock().push((name, FsMount::Nodev(mount)));
}

/// ブロック装置の上のもの (もと、data、読むだけか)
pub fn register_filesystem_dev(name: &'static str, mount: fn(Option<&str>, &str, bool) -> Result<InodeRef, i64>) {
    FILESYSTEMS.lock().push((name, FsMount::Dev(mount)));
}

/// fuse.NAME と fuseblk.NAME は fuse と fuseblk (NAME はサーバーの名前: Linux の FS_HAS_SUBTYPE)
fn fs_base(name: &str) -> &str {
    match name.split_once('.') {
        Some((b @ ("fuse" | "fuseblk"), sub)) if !sub.is_empty() => b,
        _ => name,
    }
}

fn find_fs(name: &str) -> Result<FsMount, i64> {
    let name = fs_base(name);
    FILESYSTEMS.lock().iter().find(|(n, _)| *n == name).map(|&(_, f)| f).ok_or(-ENODEV)
}

/// 種類が name のファイルシステムの根を新しく作る (知らない種類は ENODEV)
pub fn mount_nodev(name: &str) -> Result<InodeRef, i64> {
    mount_nodev_data(name, "")
}

/// mount_nodev に data (オプション) をわたして (ブロック装置の上のものは、もとがないので mount_fs と同じ EINVAL)
pub fn mount_nodev_data(name: &str, data: &str) -> Result<InodeRef, i64> {
    mount_fs(name, None, data, false)
}

/// 種類が name のファイルシステムの根を新しく作る (mount(2) と fsconfig の FSCONFIG_CMD_CREATE): 装置のないものは
/// data から、ブロック装置の上のものは、もと (source) と読むだけかも
/// 特権のない人 (global_admin でない) がマウントできないものは EPERM (Linux の mount_capable: FS_USERNS_MOUNT のないもの)。
/// ブロック装置の上のもの (vfat、fuseblk) は、装置を開く許しを見ずに開くので、みな
pub fn mount_fs(name: &str, source: Option<&str>, data: &str, ro: bool) -> Result<InodeRef, i64> {
    let f = find_fs(name)?;
    if (matches!(f, FsMount::Dev(_)) || matches!(fs_base(name), "fusectl" | "securityfs" | "efivarfs")) && !global_admin() {
        return Err(-crate::cred::EPERM);
    }
    match f {
        FsMount::Nodev(f) => f(data),
        FsMount::Dev(f) => f(source, data, ro),
    }
}

/// ファイルシステムの名前と、装置がいらないか (置いた順: /proc/filesystems)
pub fn filesystems() -> alloc::vec::Vec<(&'static str, bool)> {
    FILESYSTEMS.lock().iter().map(|&(n, f)| (n, matches!(f, FsMount::Nodev(_)))).collect()
}

/// dir (すでにあるディレクトリ) の上に fs の根をかぶせる (いまの表に)
pub fn mount(path: &str, fsroot: InodeRef, source: &str, fstype: &str) -> Result<(), i64> {
    mount_ro(path, fsroot, source, fstype, false, 0)
}

/// ns がはじめのマウントの namespace の表か
fn is_init_mnt(ns: &Rc<MountNs>) -> bool {
    Rc::ptr_eq(ns, &init_mnt())
}

/// ns のマウントの表 (かぶせたもの、読むだけなどの印) を変えたあと、表の借りを返してから: 大きなロックなしの道 (statc、
/// fastdir) に見せる写しを作りなおし、パスの覚えを古くして、いま前の表で ext4 を書きかえているものが終わるのを待つ (そちらは
/// ext4 のロックの中で、全体の版が引く前と同じかを見る: fastdir::still)。戻ったあとに、読むだけになったところへ書くものはない
fn mounts_changed(ns: &MountNs) {
    ns.view().refresh(&ns.list.borrow());
    names_changed();
    drop(crate::smp::fs_lock());
}

pub fn mount_ro(path: &str, fsroot: InodeRef, source: &str, fstype: &str, ro: bool, attrs: u32) -> Result<(), i64> {
    check_mnt(path)?;
    if resolve("", path, true)?.meta().is_dir() != fsroot.meta().is_dir() {
        return Err(-ENOTDIR);
    }
    // 同じファイルシステム (分けあうもの: cgroup2) を、それがかぶさっているところ (いちばん上のマウントの根) にもう一度は
    // EBUSY (16。Linux の do_add_mount の "Refuse the same filesystem on the same mount point")
    {
        let (target, _) = lookup("", path, true)?;
        let ns = current_mnt();
        let l = ns.list.borrow();
        if l.iter().rev().find(|m| m.target == target).is_some_and(|m| m.root.id().0 == fsroot.id().0) {
            return Err(-16);
        }
    }
    mount_at(path, fsroot, "/", source, fstype, ro, attrs, 0)
}

/// bind マウント (MS_BIND): src (先頭 / なし、たどったあと) の root (ディレクトリかファイル。path も同じ種類) を path に。mountinfo の root の欄と、
/// もと・種類は、src をふくむマウントのもの (Linux と同じ。前の aios は もと が "/src"、種類が "none" だった)
/// recursive (MS_REC) なら、src の下のマウント (src をふくむマウントより上に重なっているもの) も写して、path の下の同じ
/// ところへ (Linux の copy_tree。写すのは置く前: path が src の下でも、置いたものは写さない)。知らせは上から
pub fn mount_bind(path: &str, root: InodeRef, src: &str, ro: bool, attrs: u32, recursive: bool) -> Result<(), i64> {
    check_mnt(src)?;
    check_mnt(path)?;
    let (root_path, source, fstype, from_attrs, from_ro, locked) = bind_source(src);
    let subs: Vec<Mount> = if recursive {
        let ns = current_mnt();
        let l = ns.list.borrow();
        let from = containing(&l, src, l.len()).map_or(0, |i| i + 1);
        l[from..].iter().filter(|m| m.target != src && under(&m.target, src)).cloned().collect()
    } else {
        Vec::new()
    };
    mount_at(path, root, &root_path, &source, &fstype, ro || from_ro, attrs | from_attrs, locked)?;
    if subs.is_empty() {
        return Ok(());
    }
    let ns = current_mnt();
    let target = ns.list.borrow().last().map(|m| m.target.clone()).unwrap_or_default();
    let mut ids = Vec::new();
    for mut m in subs {
        m.id = new_mnt_id();
        m.target = join_rel(&target, below(&m.target, src));
        ids.push(m.id);
        ns.list.borrow_mut().push(m);
    }
    mounts_changed(&ns);
    for id in ids {
        mnt_note(&ns, id, notify::FS_MNT_ATTACH);
    }
    Ok(())
}

/// src (たどったあと) をふくむマウントの、bind したときの (root の欄, もと, 種類, 印, 読むだけ, 外せない印)。印はもとの
/// マウントのものを受けつぐ (Linux の clone_mnt)
fn bind_source(src: &str) -> (String, String, String, u32, bool, u32) {
    let from = |m: &Mount, p: &str| {
        let rel = below(p, &m.target);
        let rp = if rel.is_empty() { m.root_path.clone() } else { alloc::format!("{}/{}", m.root_path.trim_end_matches('/'), rel) };
        (rp, m.source.clone(), m.fstype.clone(), m.attrs, m.ro, m.locked)
    };
    // はなれたマウントから (fsmount の fd を /proc/self/fd/N で): その木のもの
    if let Some(id) = detached_id(src) {
        let (d, p) = (DETACHED.get(), home::plain(src));
        if let Some(d) = d.get(&id) {
            return from(&d.mounts[containing(&d.mounts, p, d.mounts.len()).unwrap_or(0)], p);
        }
    }
    let ns = current_mnt();
    let l = ns.list.borrow();
    match containing(&l, src, l.len()) {
        Some(i) => from(&l[i], src),
        None => match &*ns.top.borrow() {
            Some(t) => from(t, src),
            None => from(&first_root(&ns), src),
        },
    }
}

/// path が t の下 (t そのものも)。t が "" (ルート) ならどれも
fn under(path: &str, t: &str) -> bool {
    t.is_empty() || path == t || (path.len() > t.len() && path.starts_with(t) && path.as_bytes()[t.len()] == b'/')
}

/// l[..before] のうち、path をふくむいちばん深いマウント (同じところに重ねたものは上のもの)。なければルート (None)
fn containing(l: &[Mount], path: &str, before: usize) -> Option<usize> {
    l[..before].iter().enumerate().filter(|(_, m)| under(path, &m.target)).max_by_key(|(_, m)| m.target.len()).map(|(i, _)| i)
}

fn mount_at(path: &str, fsroot: InodeRef, root_path: &str, source: &str, fstype: &str, ro: bool, attrs: u32, locked: u32) -> Result<(), i64> {
    let ns = current_mnt();
    let (target, dir) = lookup("", path, true)?;
    note_attrs(attrs, &fsroot);
    let id = new_mnt_id();
    ns.list.borrow_mut().push(Mount { id, at: dir.id(), on: Some(dir), root: fsroot, root_path: root_path.into(), source: source.into(), target, fstype: fstype.into(), ro, attrs, locked, below: 0 });
    mounts_changed(&ns);
    mnt_note(&ns, id, notify::FS_MNT_ATTACH);
    Ok(())
}

/// マウントのできごと (fanotify の FAN_MNT_ATTACH と FAN_MNT_DETACH、動かしたものは両方: Linux の mnt_notify)。番号は
/// unique_mnt_id のもの。namespace を写したときのものは知らせない (Linux も)
fn mnt_note(ns: &MountNs, id: u32, mask: u32) {
    notify::mnt(ns.id, unique_mnt_id(id as u64), mask);
}

/// マウントの表のうち、大きなロックなしで名前を 1 つ引くもの (statc::learn_lookup) が見るところ: マウント先 (かぶせてある
/// ディレクトリやファイル) の id。引いたものがマウント先なら、ふつうの道 (cross) に任せる。namespace ごとに 1 つ
struct View {
    /// 書きなおしているあいだ奇数 (表がずれるので、途中を読むと、ずっとあるマウント先を見落とす)
    seq: core::sync::atomic::AtomicU64,
    /// inode の番号 | fs << 48。0 は空き
    at: [core::sync::atomic::AtomicU64; 64],
    /// at に入りきらない (みなマウント先かもしれない)
    many: core::sync::atomic::AtomicBool,
}

/// はじめの namespace のもの (Rc にさわらずに引けるように、ここに)
static INIT_VIEW: View = View::new();

// [lockless]
fn mount_key(id: (usize, u64)) -> u64 {
    id.1 | (id.0 as u64) << 48
}

impl View {
    const fn new() -> View {
        use core::sync::atomic::{AtomicBool, AtomicU64};
        View { seq: AtomicU64::new(0), at: [const { AtomicU64::new(0) }; 64], many: AtomicBool::new(false) }
    }

    /// 表 l に合わせる (大きなロックの中で)
    fn refresh(&self, l: &[Mount]) {
        use core::sync::atomic::Ordering::SeqCst;
        self.seq.fetch_add(1, SeqCst);
        self.many.store(l.len() > self.at.len(), SeqCst);
        for (i, slot) in self.at.iter().enumerate() {
            slot.store(l.get(i).map_or(0, |m| mount_key(m.at)), SeqCst);
        }
        self.seq.fetch_add(1, SeqCst);
    }

    /// id のものがマウント先か (かもしれないなら true)
    // [lockless]
    fn has(&self, id: (usize, u64)) -> bool {
        use core::sync::atomic::Ordering::SeqCst;
        let (seq, k) = (self.seq.load(SeqCst), mount_key(id));
        seq & 1 != 0 || self.many.load(SeqCst) || self.at.iter().any(|m| m.load(SeqCst) == k) || self.seq.load(SeqCst) != seq
    }
}

/// id のものが、p のマウントの namespace でマウント先か (大きなロックなしで。かもしれないなら true)
// [lockless]
pub fn is_mount_at(p: &crate::proc::Proc, id: (usize, u64)) -> bool {
    p.cred.ns.mnt.as_ref().map_or(&INIT_VIEW, |n| n.view()).has(id)
}

/// p のマウントの namespace の番号 (statc が、パスの答えを namespace ごとに分ける)
// [lockless]
pub fn mnt_tag(p: &crate::proc::Proc) -> u64 {
    p.cred.ns.mnt.as_ref().map_or(crate::ns::INIT_MNT, |n| n.id)
}

/// path (先頭 / なし、たどったあと) のあるマウントを 1 語に (statc の表): 番号と、WORD_RO、WORD_ROOT。わからなければ
/// (はなれたマウントの中) 0
pub fn mount_word(path: &str) -> u64 {
    if path.starts_with('\0') {
        return 0;
    }
    let (id, root) = mount_of(path);
    id | if check_writable(path).is_err() { WORD_RO } else { 0 } | if root { WORD_ROOT } else { 0 }
}

/// 書けない (マウントかファイルシステムが読むだけ: check_writable が EROFS)
pub const WORD_RO: u64 = 1 << 62;
/// マウントの根
pub const WORD_ROOT: u64 = 1 << 63;

/// path がマウントの根か (umount できるか: Linux の can_umount の path_mounted)
pub fn mounted(path: &str) -> bool {
    let Ok(top) = resolve("", path, true) else { return false };
    current_mnt().list.borrow().iter().any(|m| m.root.id() == top.id())
}

/// path にかぶせてあるもの (いちばん上) の印を attrs (ATTR_RDONLY も) に (mount -o remount,ro。Linux の do_reconfigure_mnt と
/// do_remount の set_mount_attributes: 前の印は残らない)。keep_atime なら atime のしかたは前のまま。sb なら
/// ファイルシステムも読むだけに / 書けるように (Linux の順: 印を外せるか、ファイルシステム、それからマウントの印)
pub fn remount(path: &str, attrs: u32, keep_atime: bool, sb: bool, data: &str) -> Result<(), i64> {
    check_mnt(path)?;
    let ns = current_mnt();
    let ro = attrs & ATTR_RDONLY != 0;
    let want = |m: &Mount| attrs | if keep_atime { m.attrs & (ATTR_ATIME | ATTR_NODIRATIME) } else { 0 };
    // path のマウントに f を。前は根の inode でさがしていたので、bind した (根が同じ) あとのほうを変えていた。
    // はじめの根は表にないので、無名の口 (top) に
    let with = |f: &mut dyn FnMut(&mut Mount) -> Result<InodeRef, i64>| -> Result<InodeRef, i64> {
        if path.is_empty() {
            return f(ns.top.borrow_mut().get_or_insert_with(|| first_root(&ns)));
        }
        let mut l = ns.list.borrow_mut();
        let i = containing(&l, path, l.len()).filter(|&i| l[i].target == path).ok_or_else(|| crate::why::inval())?;
        f(&mut l[i])
    };
    let root = with(&mut |m| {
        if sb && !may_change_sb(m.root.id().0) {
            return Err(-crate::cred::EPERM);
        }
        m.clone().set_attrs(want(m)).map(|_| m.root.clone())
    })?;
    if sb {
        // オプションを変えられるのは tmpfs だけ (ほかは、前から見ていない)
        if !data.is_empty() && root.as_any().is::<crate::tmpfs::TmpInode>() {
            crate::tmpfs::reconfigure(&root, &crate::tmpfs::parse_data(data)?)?;
        }
        remount_sb(&root, ro)?;
    }
    with(&mut |m| m.set_attrs(want(m)).map(|_| m.root.clone()))?;
    mounts_changed(&ns);
    Ok(())
}

/// はじめの根のマウント (印を変えるまでは表にない)
fn first_root(ns: &MountNs) -> Mount {
    let (source, fstype) = ROOT_INFO.get().clone();
    Mount { id: ns.root_id.get(), at: (0, 0), on: None, root: ROOT.get().clone().expect("no root filesystem"), root_path: "/".into(), source, target: String::new(), fstype, ro: false, attrs: 0, locked: 0, below: 0 }
}

/// root のファイルシステムを、読むだけに / 書けるように (Linux の reconfigure_super)。読むだけにするのは、書ける口で開いた
/// ファイルと、消したのにまだ開いているファイルがあれば EBUSY (sb_prepare_remount_readonly)。みな書いて、きれいに止める
pub fn remount_sb(root: &InodeRef, ro: bool) -> Result<(), i64> {
    const EBUSY: i64 = 16;
    let fs = root.id().0;
    if ro && !sb_ro(fs) {
        if in_use_to_write(fs) {
            return Err(-EBUSY);
        }
        // 眠って待てるものを先に。そのあいだに開いたものがないか、もう一度見る
        let _ = sync_one_wait(root, None);
        if in_use_to_write(fs) {
            return Err(-EBUSY);
        }
        set_sb_ro(fs, true);
        root.settle();
    } else {
        set_sb_ro(fs, ro);
    }
    Ok(())
}

/// ファイルシステム fs に、書ける口で開いたもの (Linux の mnt_get_writers) か、消したのにまだ開いているもの (s_remove_count) が
/// あるか。写したもの (mmap) は、開いたものをもっている。もっていなければ (大きなロックなしの mmap)、書ける共有の写しだけ
fn in_use_to_write(fs: usize) -> bool {
    let (mut writes, mut open) = (false, Vec::new());
    crate::proc::each_open_file(|of| {
        if let Some((ino, _)) = of.node().filter(|n| n.0.id().0 == fs) {
            writes |= of.writable();
            open.push(ino.clone());
        }
    });
    crate::proc::each_vma(|v| {
        if let crate::vm::Backing::File { ino, .. } = &v.back
            && ino.id().0 == fs
        {
            writes |= v.file.as_ref().map_or(v.shared && !v.nowrite, |f| f.try_borrow().is_ok_and(|of| of.writable()));
            open.push(ino.clone());
        }
    });
    writes || open.iter().any(|i| i.meta().nlink == 0)
}

/// path (先頭 / なし、たどったあとのもの) に書いてよいか: いちばん深いマウント (path がその下にあるもの) が
/// 読むだけなら EROFS
pub fn check_writable(path: &str) -> Result<(), i64> {
    const EROFS: i64 = 30;
    if seat(path, |s| s.ro || s.fs.is_some_and(sb_ro)) { Err(-EROFS) } else { Ok(()) }
}

/// パスのあるマウント (Linux の path->mnt の見えるところ)
struct Seat<'a> {
    /// マウントの番号
    id: u64,
    ro: bool,
    attrs: u32,
    /// そのファイルシステム。わからなければ (名札のない namespace のもの) None
    fs: Option<usize>,
    /// マウントの根がファイルシステムのどこか
    root_path: &'a str,
    /// マウントの根からのパス (先頭 / なし。"" ならマウントの根)
    rel: &'a str,
}

impl<'a> Seat<'a> {
    fn of(m: &'a Mount, path: &'a str) -> Seat<'a> {
        Seat { id: m.id as u64, ro: m.ro, attrs: m.attrs, fs: Some(m.root.id().0), root_path: &m.root_path, rel: below(path, &m.target) }
    }

    /// ファイルシステムの中のどこか (inode の番号のかわり: Linux なら dentry)
    fn place(&self) -> Option<(usize, String)> {
        Some((self.fs?, join_rel(self.root_path.trim_matches('/'), self.rel)))
    }
}

/// path (先頭 / なし、たどったあと) をふくむいちばん深いマウントを f に: いまの namespace の表で。印つきなら、はなれたマウントの木か、
/// その namespace の表 (もうなければ、のこした印) で
fn seat<T>(path: &str, f: impl FnOnce(&Seat) -> T) -> T {
    // なにもわからない: いちばんきびしく
    let lost = Seat { id: 0, ro: true, attrs: ATTR_NOSUID | ATTR_NODEV | ATTR_NOEXEC, fs: None, root_path: "", rel: path };
    if let Some(id) = detached_id(path) {
        let d = DETACHED.get();
        let rel = home::plain(path);
        let m = d.get(&id).map(|d| &d.mounts).and_then(|ms| containing(ms, rel, ms.len()).map(|i| &ms[i]));
        return match m {
            Some(m) => f(&Seat::of(m, rel)),
            // 口を閉じて捨てたもの (cwd にしていたなど)
            None => f(&Seat { id: id as u64, ..lost }),
        };
    }
    match World::of(path) {
        (World::Live(ns), p) => {
            let l = ns.list.borrow();
            if let Some(i) = containing(&l, p, l.len()) {
                return f(&Seat::of(&l[i], p));
            }
            // 根: pivot_root したもの (か、印を変えたはじめの根) は、そのマウントの印も
            let top = ns.top.borrow();
            let id = ns.root_id.get() as u64;
            match &*top {
                Some(t) => f(&Seat { id, ..Seat::of(t, p) }),
                None => f(&Seat { id, ro: false, attrs: 0, fs: ROOT.get().as_ref().map(|r| r.id().0), root_path: "/", rel: p }),
            }
        }
        (World::Gone(stones), p) => match stones.iter().filter(|s| under(p, &s.target)).max_by_key(|s| s.target.len()) {
            Some(s) => f(&Seat { id: s.id as u64, ro: s.ro, attrs: s.attrs, fs: Some(s.fs), root_path: &s.root_path, rel: below(p, &s.target) }),
            None => f(&lost),
        },
    }
}

/// パスを見る namespace
enum World {
    Live(Rc<MountNs>),
    /// もうない namespace の、のこした印
    Gone(alloc::sync::Arc<[Stone]>),
}

impl World {
    /// path の印の namespace (なければいまのもの) と、その中のパス
    fn of(path: &str) -> (World, &str) {
        let Some((id, p)) = home::split(path) else { return (World::Live(current_mnt()), path) };
        let w = match mnt_ns_of(id) {
            Some(ns) => World::Live(ns),
            None => World::Gone(Home::find(id).and_then(|h| h.stones()).unwrap_or_default()),
        };
        (w, p)
    }
}

/// 番号 id (ns.id) の、生きているマウントの namespace
fn mnt_ns_of(id: u64) -> Option<Rc<MountNs>> {
    if id == crate::ns::INIT_MNT {
        return Some(init_mnt());
    }
    ALL_MNT.get().iter().filter_map(|w| w.upgrade()).find(|n| n.id == id)
}

/// いまの namespace のマウントのパスか (Linux の check_mnt)。ほかの namespace のものは、動かすことも、写すことも、印を変えることも
/// できない (EINVAL)
pub fn check_mnt(path: &str) -> Result<(), i64> {
    if home::split(path).is_some() { Err(crate::why::inval()) } else { Ok(()) }
}

/// atime を覚えるファイルシステム (ext4) を strictatime でマウントしたことがあるか (あれば file_accessed は覚え
/// (statc::atime_fresh) を使わず、毎回マウントを見る。覚えは inode ごとで、どのマウントから読んだかを持たないので)
pub static STRICT_SEEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// どれかのファイルシステムを strictatime でマウントしたことがあるか (なければ、relatime の決まりで変えなくてよいものは
/// マウントを見ずにすむ)
static STRICT_ANY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// ext4 のものを noexec でマウントしたことがあるか (あれば、実行できるように写すのは、マウントを見るふつうの道で:
/// vm::fast_mmap_file)
pub static NOEXEC_SEEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn note_attrs(attrs: u32, root: &InodeRef) {
    if attrs & ATTR_NOEXEC != 0 && root.fast_stat() {
        NOEXEC_SEEN.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    if attrs & ATTR_ATIME == ATTR_STRICTATIME {
        STRICT_ANY.store(true, core::sync::atomic::Ordering::Relaxed);
        if root.page_cacheable() {
            STRICT_SEEN.store(true, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

const O_NOATIME: u32 = 0o1000000;
const SEC: u64 = 1_000_000_000;

/// relatime の決まり (Linux の relatime_need_update と、いまと同じなら書かない atime_needs_update) で、いま (now: その
/// ファイルシステムの細かさに切ったもの) 読んでも atime を変えなくてよいなら、変えなくてよいあいだ (この秒の前まで):
/// atime が mtime と ctime より新しければ 1 日たつまで。いまと同じなら、いまだけ (覚えない)
// [lockless]
fn relatime_until(m: &Meta, now: u64) -> Option<u64> {
    const DAY: u64 = 86400;
    let (a, now_s) = (m.atime, now / SEC);
    if m.mtime < a && m.ctime < a && now_s.saturating_sub(a / SEC) < DAY {
        Some(a / SEC + DAY)
    } else if a == now {
        Some(now_s)
    } else {
        None
    }
}

/// 大きなロックなしの read と getdents: 読んでも atime を変えなくてよいか (O_NOATIME で開いた、atime を持たない、
/// file_accessed が覚えた「変えなくてよい」がいまも正しい、覚えになければ inode の時刻 (fast_meta) が relatime の決まりで
/// 変えなくてよい: それを覚える)。わからなければふつうの道へ (そこで file_accessed)
// [lockless]
pub fn atime_fresh(ino: &InodeRef, flags: u32) -> bool {
    let gran = ino.atime_gran();
    if flags & O_NOATIME != 0 || gran == 0 {
        return true;
    }
    if STRICT_SEEN.load(core::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    let now = crate::timer::coarse_epoch_ns();
    let now = now - now % gran;
    let id = ino.id();
    if crate::statc::atime_fresh(id, now / SEC) {
        return true;
    }
    let ver = crate::statc::ino_ver(id);
    match ino.fast_meta().and_then(|m| relatime_until(&m, now)) {
        Some(until) => {
            crate::statc::atime_learn(id, ver, until);
            true
        }
        None => false,
    }
}

/// 開いたファイルを読んだ (read、pread、mmap、getdents、exec: Linux の file_accessed と touch_atime)。O_NOATIME で開いた
/// もの、atime を持たないもの (atime_gran が 0)、noatime のマウント、nodiratime のマウントのディレクトリ、chattr +A、
/// 読むだけのマウントは変えない。relatime (ふつう) は、atime が mtime か ctime より前 (同じも) か、1 日より前のときだけ、
/// strictatime はいつも。いまと同じ (その細かさで) なら書かない。ext4 は「変えなくてよい」を覚え (statc::atime_fresh)、
/// 大きなロックなしの read と getdents はそれを見て、変えるかもしれなければふつうの道へ。覚えるのは、どのマウントから
/// 読んでも同じになるわけ (relatime の決まり、いまと同じ、chattr +A) だけ: noatime などのマウントで読んだものは覚えない
/// (同じ inode を relatime のマウントからも読めるので)
pub fn file_accessed(ino: &InodeRef, path: &str, flags: u32) {
    let gran = ino.atime_gran();
    if flags & O_NOATIME != 0 || gran == 0 {
        return;
    }
    // ext4 は、ext4 が書く時刻 (粗い時計) と同じもので
    let now = if gran >= SEC || ino.page_cacheable() { crate::timer::coarse_epoch_ns() } else { crate::timer::stamp_ns() };
    let now = now - now % gran;
    let id = ino.id();
    let strict_seen = if ino.page_cacheable() { STRICT_SEEN.load(core::sync::atomic::Ordering::Relaxed) } else { STRICT_ANY.load(core::sync::atomic::Ordering::Relaxed) };
    let cached = ino.page_cacheable() && !strict_seen;
    if cached && crate::statc::atime_fresh(id, now / SEC) {
        return;
    }
    let ver = crate::statc::ino_ver(id);
    let m = ino.meta();
    let learn = |until: u64| {
        if cached {
            crate::statc::atime_learn(id, ver, until);
        }
    };
    let until = relatime_until(&m, now);
    if !strict_seen && let Some(u) = until {
        learn(u);
        return;
    }
    // 開いたファイルのパスは / から (マウントの表は先頭の / なし)
    let path = path.trim_start_matches('/');
    let attrs = mount_flags(path);
    if attrs & ATTR_ATIME == ATTR_NOATIME || (m.is_dir() && attrs & ATTR_NODIRATIME != 0) || check_writable(path).is_err() {
        return;
    }
    if if attrs & ATTR_ATIME == ATTR_STRICTATIME { m.atime == now } else { until.is_some() } {
        return;
    }
    // chattr +A (FS_NOATIME_FL): 印を変えれば inode を書くので、覚えはそのとき古くなる
    if ino.fs_flags().is_ok_and(|f| f & 0x80 != 0) {
        learn(u64::MAX);
        return;
    }
    ino.ready(Soon::Attr);
    if ino.set_atime(now).is_ok()
        && cached
        && let Some(u) = relatime_until(&Meta { atime: now, ..m }, now)
    {
        crate::statc::atime_learn(id, crate::statc::ino_ver(id), u);
    }
}

/// ファイルシステム fs の path (たどったあと) のあるマウントの (読むだけか, ATTR_*)。access(2) で見る。path のところにあるのが
/// ほかのファイルシステム (たどったリンクが名前のないもの (memfd など) をさしていた) なら、どちらもない
pub fn mount_says(path: &str, fs: usize) -> (bool, u32) {
    seat(path, |s| if s.fs.is_none_or(|f| f == fs) { (s.ro, s.attrs) } else { (false, 0) })
}

/// path (たどったあと) のあるマウントの印 (ATTR_NOEXEC など: exec、mmap、デバイスを開くときに見る)
pub fn mount_flags(path: &str) -> u32 {
    seat(path, |s| s.attrs)
}

/// path (たどったあと) のあるマウントの印を statfs の f_flags に (Linux の calculate_f_flags: マウントのものと、ファイルシステムの
/// 読むだけ)。コンテナの道具は、ここで見た印をつけて、マウントしなおす
pub fn mount_st(path: &str) -> u64 {
    const ST: [(u32, u64); 5] = [(ATTR_NOSUID, 0x2), (ATTR_NODEV, 0x4), (ATTR_NOEXEC, 0x8), (ATTR_NODIRATIME, 0x800), (ATTR_NOSYMFOLLOW, 0x2000)];
    seat(path, |s| {
        let atime = match s.attrs & ATTR_ATIME {
            ATTR_NOATIME => 0x400,
            ATTR_STRICTATIME => 0,
            _ => 0x1000,
        };
        let ro = (s.ro || s.fs.is_some_and(sb_ro)) as u64;
        ST.iter().filter(|(a, _)| s.attrs & a != 0).fold(ST_VALID | ro | atime, |f, (_, st)| f | st)
    })
}

/// f_flags があるという印 (f_flags を知らない古いカーネルは 0)
pub const ST_VALID: u64 = 0x20;

/// path にかぶせてあるもの (いちばん上) を外す。detach (MNT_DETACH) なら、その下にあるマウントもいっしょに (Linux の
/// umount_tree)
pub const MNT_FORCE: u64 = 1;
pub const MNT_DETACH: u64 = 2;
pub const MNT_EXPIRE: u64 = 4;

/// MNT_EXPIRE の印をつけたマウントの番号 (Linux の mnt_expiry_mark)
static EXPIRING: crate::spinlock::SpinLock<Vec<u32>> = crate::spinlock::SpinLock::new(Vec::new());

/// path (先頭 / なし、たどったあと) を使っているもの (開いたファイル、写したファイル、cwd、root) の持ち主のマウント:
/// path をふくむいちばん深いマウント。同じところに重ねたものは、そのファイルのファイルシステム (fs) のもののうち上の
/// もの (下のマウントで開いたファイルは、上にかぶせたマウントを止めない)
fn owner(l: &[Mount], path: &str, fs: Option<usize>) -> Option<usize> {
    let top = containing(l, path, l.len())?;
    let same_fs = fs.and_then(|fs| (0..=top).rev().find(|&i| l[i].target == l[top].target && l[i].root.id().0 == fs));
    Some(same_fs.unwrap_or(top))
}

/// マウント i を使っているか (Linux の propagate_mount_busy の数): 下のマウントがある (あとからマウント先の中に
/// かぶせたもの。同じところに重ねたものも) か、この namespace のプロセスがその中のものを使っている (proc::each_path_in_mnt)
fn mount_busy(ns: &MountNs, l: &[Mount], i: usize) -> bool {
    if l[i + 1..].iter().any(|m| under(&m.target, &l[i].target) && m.below != l[i].id) {
        return true;
    }
    let mut used = false;
    crate::proc::each_path_in_mnt(ns.id, |p, ino| {
        // はなれたマウント ("\0mnt:N") のものは、どのマウント先の下でもない
        used |= !used && !p.starts_with('\0') && owner(l, p, ino.map(|id| id.0)) == Some(i);
    });
    used
}

/// umount2 (Linux の do_umount): path (たどったあと) がマウントの根でなければ EINVAL (ルートも)。MNT_EXPIRE は
/// DETACH か FORCE といっしょ、または root (chroot の根) のマウントなら EINVAL、使っていれば EBUSY、印がなければ印を
/// つけて EAGAIN、あれば外す。MNT_DETACH は使っていても下のマウントごと外す。ほかは使っていれば EBUSY (mount_busy)。
/// MNT_FORCE は、外せるかを見る前にファイルシステムに知らせる (Linux の umount_begin: Inode::umount_begin。FUSE はつながりを
/// 切る。tmpfs と ext4 は何もしない)。
/// ないもの: Linux はマウントを通ってたどるたび (mntput) に MNT_EXPIRE の印を消すが、aios は消さない (2 回目はいつも外す)
pub fn umount(path: &str, flags: u64) -> Result<(), i64> {
    const EBUSY: i64 = 16;
    const EAGAIN: i64 = 11;
    check_mnt(path)?;
    let detach = flags & MNT_DETACH != 0;
    let ns = current_mnt();
    let mut l = ns.list.borrow_mut();
    let i = containing(&l, path, l.len()).filter(|&i| l[i].target == path).ok_or_else(|| crate::why::inval())?;
    if flags & MNT_EXPIRE != 0 {
        let root = crate::proc::current().files().root.clone();
        if flags & (MNT_FORCE | MNT_DETACH) != 0 || containing(&l, &root, l.len()) == Some(i) {
            return Err(crate::why::inval());
        }
        if mount_busy(&ns, &l, i) {
            return Err(-EBUSY);
        }
        let mut marks = EXPIRING.lock();
        if !marks.contains(&l[i].id) {
            marks.push(l[i].id);
            return Err(-EAGAIN);
        }
    }
    if flags & MNT_FORCE != 0 {
        l[i].root.umount_begin();
    }
    if !detach && mount_busy(&ns, &l, i) {
        return Err(-EBUSY);
    }
    let gone = take_mount(&mut l, i, detach);
    drop(l);
    dropped(&ns, gone);
    Ok(())
}

/// l の i 番めを外す (tree なら、その下のマウントごと。かくれていたもの (below) は残って、見えるようになる)
fn take_mount(l: &mut Vec<Mount>, i: usize, tree: bool) -> Vec<Mount> {
    let first = l.remove(i);
    let mut gone = Vec::new();
    let hidden: Vec<u32> = l.iter_mut().filter(|m| m.below == first.id).map(|m| (m.below = 0, m.id).1).collect();
    if tree {
        let mut k = i;
        while k < l.len() {
            if under(&l[k].target, &first.target) && !hidden.contains(&l[k].id) {
                gone.push(l.remove(k));
            } else {
                k += 1;
            }
        }
    }
    gone.insert(0, first);
    gone
}

/// ns の表から外したもの (表の借りは返してから): 知らせと、もうどこにもないファイルシステムの後片づけ
fn dropped(ns: &MountNs, gone: Vec<Mount>) {
    EXPIRING.lock().retain(|&m| !gone.iter().any(|g| g.id == m));
    for m in &gone {
        mnt_note(ns, m.id, notify::FS_MNT_DETACH);
    }
    mounts_changed(ns);
    // 閉じたファイルの棚 (file::Shelf) に、外したものの inode が残らないように
    crate::file::shelf_flush_all();
    // どこにもマウントしていないファイルシステムに知らせる (Linux の deactivate_super と kill_sb: FUSE は切る)
    let left: alloc::collections::BTreeSet<usize> = all_roots().iter().map(|r| r.id().0).collect();
    for m in gone {
        if !left.contains(&m.root.id().0) {
            m.root.unmounted();
        }
    }
}

// ---- マウント先の名前と、名前を変えたもの ----
// Linux のマウント先と bind のもと、cwd と開いたものは dentry なので、上のディレクトリの名前が変わってもついていく。aios は
// パスの文字でも覚えているので、名前を変えたところ (renamed) でみな書きかえる

/// 生きているマウントの表をみな
fn all_tables() -> Vec<Rc<MountNs>> {
    let mut t = alloc::vec![init_mnt()];
    t.extend(ALL_MNT.get().iter().filter_map(|w| w.upgrade()));
    t
}

/// path (先頭 / なし) の名前のあるマウント: path そのものにかぶせたものは入れない (path がマウント先なら、その下のもの)
fn holder(l: &[Mount], path: &str) -> Option<usize> {
    l.iter().enumerate().filter(|(_, m)| m.target != path && under(path, &m.target)).max_by_key(|(_, m)| m.target.len()).map(|(i, _)| i)
}

/// path が base の下か (base 自身も) を、ものとして: path か、その上のどれかが、base と同じファイルシステムの同じところか。ほかの
/// namespace のパスは、文字ではくらべられない (Linux の landlock は inode でくらべながら、マウントをこえて上へ行く)
pub fn beneath_far(path: &str, base: &str) -> bool {
    let Some(b) = seat(base, |s| s.place()) else { return false };
    let mut p = path;
    loop {
        if seat(p, |s| s.place()).is_some_and(|x| x == b) {
            return true;
        }
        if home::plain(p).is_empty() {
            return false;
        }
        p = p.rsplit_once('/').map_or("", |(d, _)| d);
    }
}

/// ns の path の、そのファイルシステムの中でのパス (先頭 / なし。mountinfo の 4 つめの続き)
fn place(ns: &MountNs, path: &str) -> String {
    if let Some(id) = detached_id(path) {
        let rel = below(path, &detached_path(id));
        let d = DETACHED.get();
        let Some(ms) = d.get(&id).map(|d| &d.mounts) else { return rel.into() };
        let Some(m) = holder(ms, rel).or(Some(0)).and_then(|i| ms.get(i)) else { return rel.into() };
        return join_rel(m.root_path.trim_matches('/'), below(rel, &m.target));
    }
    if home::split(path).is_some() {
        return match World::of(path) {
            (World::Live(ns), p) => place(&ns, p),
            (World::Gone(stones), p) => {
                let s = stones.iter().filter(|s| s.target != p && under(p, &s.target)).max_by_key(|s| s.target.len()).or(stones.first());
                s.map_or(String::new(), |s| join_rel(s.root_path.trim_matches('/'), below(p, &s.target)))
            }
        };
    }
    let l = ns.list.borrow();
    match holder(&l, path) {
        Some(i) => join_rel(l[i].root_path.trim_matches('/'), below(path, &l[i].target)),
        None => join_rel(ns.top.borrow().as_ref().map_or("", |t| t.root_path.trim_matches('/')), path),
    }
}

/// ディレクトリ dir の中の name (たどったあとのパス full) に、マウントがかぶせてあるか。いまの namespace でなら Err(EBUSY)
/// (Linux の is_local_mountpoint: 名前を変えるのも消すのもできない)。ほかの namespace でだけなら、その (namespace, マウント)
/// の番号 (消したら detach_mounts へ)。rmdir なら Some(true)、unlink なら Some(false): 種類が合わないものは見ない (呼ぶ側が
/// ENOTDIR か EISDIR に)
pub fn mounts_on(dir: &InodeRef, name: &str, full: &str, rmdir: Option<bool>) -> Result<Vec<(u64, u32)>, i64> {
    const EBUSY: i64 = 16;
    let fs = dir.id().0;
    // 引く前にふるう: マウント先の終わりの名前か、同じところに重ねたもの (下のマウントの根にかぶせている)
    let stacked = |l: &[Mount], m: &Mount| l.iter().any(|o| o.id != m.id && o.target == m.target);
    let named = |m: &Mount| m.target.strip_suffix(name).is_some_and(|h| h.is_empty() || h.ends_with('/'));
    let mut near: Vec<(Rc<MountNs>, u32, (usize, u64), bool, String)> = Vec::new();
    for ns in all_tables() {
        let l = ns.list.borrow();
        for m in l.iter().filter(|m| m.at.0 == fs) {
            let s = stacked(&l, m);
            if s || named(m) {
                near.push((ns.clone(), m.id, m.at, s, m.target.clone()));
            }
        }
    }
    if near.is_empty() {
        return Ok(Vec::new());
    }
    let Ok(ino) = dir.lookup(name) else { return Ok(Vec::new()) };
    let is_dir = ino.meta().is_dir();
    if rmdir.is_some_and(|r| r != is_dir) {
        return Ok(Vec::new());
    }
    let here = current_mnt();
    // ディレクトリの名前は 1 つだけ。ファイルはリンクがいくつもあるかもしれないので、名前も見る
    let mine = if is_dir { String::new() } else { place(&here, full) };
    let mut away = Vec::new();
    for (ns, id, at, stacked, target) in near {
        if at == ino.id() && (is_dir || stacked || place(&ns, &target) == mine) {
            if Rc::ptr_eq(&ns, &here) {
                return Err(-EBUSY);
            }
            away.push((ns.id, id));
        }
    }
    Ok(away)
}

/// 消したもの (上書きしたものも) にほかの namespace でかぶせてあったマウント (mounts_on) を外す (Linux の detach_mounts)
pub fn detach_mounts(ids: &[(u64, u32)]) {
    for &(n, id) in ids {
        let Some(ns) = all_tables().into_iter().find(|t| t.id == n) else { continue };
        let gone = {
            let mut l = ns.list.borrow_mut();
            let Some(i) = l.iter().position(|m| m.id == id) else { continue };
            take_mount(&mut l, i, true)
        };
        dropped(&ns, gone);
    }
}

/// 名前を変えたもの: from から to へ (変えた人の namespace の、たどったあとのパス。先頭 / なし)
pub struct Moved<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub ino: &'a InodeRef,
}

/// パスの書きかえ 1 つ: from にある id のものと、dir ならその下のものは to へ
struct Shift {
    from: String,
    to: String,
    id: (usize, u64),
    dir: bool,
}

impl Shift {
    /// p (先頭の / はあっても) の新しいパス。id は p のもの (わかれば): 同じパスでもほかのもの (消したあとに作りなおしたもの、
    /// 上にかぶせたもの) は変えない
    fn apply(&self, p: &str, id: Option<(usize, u64)>) -> Option<String> {
        let t = p.trim_start_matches('/');
        let to = if t == self.from {
            id.is_none_or(|i| i == self.id).then(|| self.to.clone())
        } else {
            (self.dir && under(t, &self.from)).then(|| join_rel(&self.to, below(t, &self.from)))
        }?;
        Some(if t.len() < p.len() { alloc::format!("/{}", to) } else { to })
    }
}

/// ファイルシステム fs の中のパスの書きかえ steps を、ns で見える名前で: その場所を見せているマウントごとに
fn in_ns(ns: &MountNs, fs: usize, steps: &[Shift]) -> Vec<Shift> {
    let mut seen: Vec<Shift> = Vec::new();
    let (l, top) = (ns.list.borrow(), ns.top.borrow());
    let (rfs, rp) = match &*top {
        Some(t) => (t.root.id().0, t.root_path.as_str()),
        None => (ROOT.get().as_ref().map_or(0, |r| r.id().0), "/"),
    };
    let roots = core::iter::once((None, rfs, rp, "")).chain(l.iter().enumerate().map(|(i, m)| (Some(i), m.root.id().0, m.root_path.as_str(), m.target.as_str())));
    for (k, _, rp, target) in roots.filter(|r| r.1 == fs) {
        let rp = rp.trim_matches('/');
        // 根そのもの (か、その上) の名前が変わっても、マウントの中の名前は変わらない。bind の外へ出たものは、もう名前がない
        for s in steps.iter().filter(|s| s.from != rp && under(&s.from, rp) && under(&s.to, rp)) {
            let from = join_rel(target, below(&s.from, rp));
            // ほかのマウントにかくれているところ
            if holder(&l, &from) == k {
                seen.push(Shift { from, to: join_rel(target, below(&s.to, rp)), id: s.id, dir: s.dir });
            }
        }
    }
    seen
}

/// 消したディレクトリの名前につける印 (Linux の d_path と同じ)
pub const DELETED: &str = " (deleted)";

/// ディレクトリ full (ino) を消した (rmdir か、rename で上書きした): そこを cwd か根にしているプロセスに inode を持たせ、文字には印を
/// つける。同じ名前で作りなおしたほかのディレクトリを指さないように (Linux は dentry を持つ)。だれかがそこにいそうなとき
/// (proc::cwd_named) だけ、名前を変えるもの (renamed) より先に呼ぶ
pub fn removed(full: &str, ino: &InodeRef) {
    let from = place(&current_mnt(), full);
    let steps = [Shift { to: alloc::format!("{}{}", from, DELETED), from, id: ino.id(), dir: false }];
    for ns in all_tables() {
        let seen = in_ns(&ns, ino.id().0, &steps);
        if seen.is_empty() {
            continue;
        }
        for s in &seen {
            crate::proc::pin_cwd(ns.id, &s.from, ino);
        }
        rewrite(&ns, &[], &|p, id, dir| if dir { seen.iter().find_map(|s| s.apply(p, id)) } else { None });
    }
}

/// いまのプロセスの cwd (cwd がその文字なら) が、消したディレクトリなら、その inode
pub fn dead_cwd(cwd: &str) -> Option<InodeRef> {
    if !cwd.ends_with(DELETED) {
        return None;
    }
    crate::proc::current().files().dead_cwd(cwd)
}

/// 開いているディレクトリ (fchdir) の、cwd に覚える名前
pub fn cwd_name(path: String, ino: &InodeRef) -> String {
    if ino.meta().nlink == 0 && !path.ends_with(DELETED) { path + DELETED } else { path }
}

/// 名前を変えた (rename。2 つを入れかえたなら moves は 2 つ) あと、文字で覚えているパスをみな新しい名前に: マウント先と bind の
/// もと、プロセスの cwd と root、開いたもの、写したもの、動かしているプログラム (proc::rename_paths)。どの namespace のものも、
/// そこから見える名前で。変えないと、cwd から先のパスが、同じ名前で作りなおしたほかのディレクトリを指し、読むだけのマウントの
/// 印は、上のディレクトリの名前が変わると外れる。
/// ディレクトリでなければ、ほかに持っている人のいるときだけ呼ぶ (Inode::others)。ソケットで送っている途中のもの (SCM_RIGHTS) と、
/// ほかのスレッドが使っている途中 (借りている) のものは、前の名前のまま (dirfd は inode からたどるので、見える名前だけ)
pub fn renamed(moves: &[Moved]) {
    let here = current_mnt();
    let fs = moves[0].ino.id().0;
    let steps: Vec<Shift> = moves.iter().map(|m| Shift { from: place(&here, m.from), to: place(&here, m.to), id: m.ino.id(), dir: m.ino.meta().is_dir() }).collect();
    let apply = |steps: &[Shift], p: &str, id: Option<(usize, u64)>| steps.iter().find_map(|s| s.apply(p, id));
    // bind のもと (root_path) はファイルシステムの中のパス
    let source = |m: &mut Mount| {
        if m.root.id().0 == fs
            && let Some(p) = apply(&steps, &m.root_path, Some(m.root.id()))
        {
            m.root_path = p;
        }
    };
    for ns in all_tables() {
        let seen = in_ns(&ns, fs, &steps);
        let mut moved = false;
        {
            let mut l = ns.list.borrow_mut();
            for m in l.iter_mut() {
                source(m);
                if let Some(t) = apply(&seen, &m.target, Some(m.at)) {
                    m.target = t;
                    moved = true;
                }
            }
            if moved {
                // 親が子より前に (move_mount と同じ)
                l.sort_by_key(|m| if m.target.is_empty() { 0 } else { m.target.split('/').count() });
            }
            ns.top.borrow_mut().iter_mut().for_each(source);
        }
        if moved {
            mounts_changed(&ns);
        }
        if seen.is_empty() {
            continue;
        }
        // 写したものは、このディレクトリの下のものがある表だけを見る (vm::PageTable::rename_vmas)
        let dirs: Vec<u8> = seen.iter().map(|s| crate::vm::dir_bit(if s.dir { &s.from } else { s.from.rsplit_once('/').map_or("", |d| d.0) })).collect();
        let f = |p: &str, id: Option<(usize, u64)>, _: bool| apply(&seen, p, id);
        rewrite(&ns, &dirs, &f);
    }
    DETACHED.get().values_mut().flat_map(|d| d.mounts.iter_mut()).for_each(source);
}

/// a と b (先頭 / なし。どちらかが "" でも) をつなぐ
fn join_rel(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.into(),
        (_, true) => a.into(),
        _ => alloc::format!("{}/{}", a, b),
    }
}

/// p (t の下) の t から先 (先頭 / なし)
fn below<'a>(p: &'a str, t: &str) -> &'a str {
    p[t.len()..].trim_start_matches('/')
}

/// pivot_root (Linux の fs/namespace.c の do_pivot_root)。root はいまのプロセスの根 (chroot の根。"" は namespace の
/// 根)、new と old はたどったあとのパス、old_dir は old のディレクトリ (マウントの上ならそのいちばん上の根)。
/// たしかめは Linux と同じ順: new か old が根と同じマウントにあれば EBUSY、根がマウントの根でない、根のマウントに親が
/// ない (はじめの namespace の根: Linux の rootfs と同じに見る。速い道ははじめの根を見ている)、new がマウントの根でない、
/// old が new の下にない、は EINVAL。
/// それから、new のマウント (N) を根のマウント (R) のいたところへ、R を old へ。namespace の根が R なら N がその
/// namespace の根になり (top)、R は old にかぶせたマウントに。ほかのマウントのパスも、そのプロセスたちの覚えている文字
/// (cwd と root、開いたものなど: proc::rename_paths) も同じに書きかえる: N の下は根の下へ、R の下は old の下へ (Linux は
/// ディレクトリで覚えているので変わらないもの)。根そのものだった cwd と root は N (Linux の chroot_fs_refs)
pub fn pivot_root(root: &str, new: &str, old: &str, old_dir: &InodeRef) -> Result<(), i64> {
    const EBUSY: i64 = 16;
    [root, new, old].into_iter().try_for_each(check_mnt)?;
    let ns = current_mnt();
    let mut l = ns.list.borrow_mut();
    let n = l.len();
    let (new_m, root_m, old_m) = (containing(&l, new, n), containing(&l, root, n), containing(&l, old, n));
    if new_m == root_m || old_m == root_m {
        return Err(-EBUSY);
    }
    let root_of = |m: Option<usize>| m.map_or(String::new(), |i| l[i].target.clone());
    // namespace の根そのもの (下にマウントのないもの) は入れかえられない: からっぽの namespace の nullfs も
    if root_of(root_m) != root || (root_m.is_none() && (is_init_mnt(&ns) || crate::nullfs::is(&self::root()))) {
        return Err(crate::why::inval());
    }
    let Some(ni) = new_m.filter(|&i| l[i].target == new) else { return Err(crate::why::inval()) };
    if !under(old, new) || !under(new, root) {
        return Err(crate::why::inval());
    }
    let nt = l[ni].target.clone();
    let rel_old = String::from(below(old, &nt));
    // 書きかえ: N の下は根の下へ、根の下 (N でないところ) は old の下へ
    let map = |p: &str| -> String {
        if under(p, &nt) {
            join_rel(root, below(p, &nt))
        } else if under(p, root) {
            join_rel(&join_rel(root, &rel_old), below(p, root))
        } else {
            p.into()
        }
    };
    // 開いたもののパスは、ここにマウントしているファイルシステムのものだけ (memfd などの名前は、パスではない)
    let here: Vec<usize> = l.iter().map(|m| m.root.id().0).chain(core::iter::once(ns.top.borrow().as_ref().map_or_else(|| self::root().id().0, |t| t.root.id().0))).collect();
    let mut nm = l.remove(ni);
    let mut rm = match root_m {
        Some(ri) => {
            let ri = if ri > ni { ri - 1 } else { ri };
            let rm = l.remove(ri);
            (nm.at, nm.on) = (rm.at, rm.on.clone());
            rm
        }
        // 根が namespace の根: N を根に (番号も)、もとの根を old にかぶせるマウントに
        None => {
            (nm.at, nm.on) = ((0, 0), None);
            let id = ns.root_id.replace(nm.id);
            let old_top = ns.top.borrow_mut().replace(Mount { target: String::new(), ..nm.clone() });
            match old_top {
                Some(mut t) => {
                    t.id = id;
                    t
                }
                None => {
                    let (source, fstype) = ROOT_INFO.get().clone();
                    Mount { id, at: (0, 0), on: None, root: ROOT.get().clone().expect("no root filesystem"), root_path: "/".into(), source, target: String::new(), fstype, ro: false, attrs: 0, locked: 0, below: 0 }
                }
            }
        }
    };
    (rm.at, rm.on) = (old_dir.id(), Some(old_dir.clone()));
    rm.target = join_rel(root, &rel_old);
    for m in l.iter_mut() {
        // もとの根を新しい根に重ねる (old が new そのもの) なら、新しい根の下のものは、もとの根にかくれる
        if rel_old.is_empty() && under(&m.target, &nt) {
            m.below = rm.id;
        }
        m.target = map(&m.target);
    }
    nm.target = String::from(root);
    // 知らせは R、それから N (どちらも動かしたもの: Linux の pivot_root の mnt_notify_add)
    let moved = [rm.id, nm.id];
    // 親が子より前に (mountinfo の親の番号と、重ねたものの上下): N のあとに R (old が N の根なら、R が上に重なる)
    if root_m.is_some() {
        l.push(nm);
    }
    l.push(rm);
    l.sort_by_key(|m| if m.target.is_empty() { 0 } else { m.target.split('/').count() });
    drop(l);
    // その namespace のプロセスの cwd と root (根そのものだったものは N: もとのパスのまま) と、開いたものなど
    rewrite(&ns, &[], &|p, id, seat| {
        let t = p.trim_start_matches('/');
        if seat && p == root {
            return Some(p.into());
        }
        if p.starts_with('\0') || id.is_some_and(|i| !here.contains(&i.0)) {
            return None;
        }
        let to = map(t);
        (to != t).then(|| if t.len() < p.len() { alloc::format!("/{}", to) } else { to })
    });
    mounts_changed(&ns);
    crate::file::shelf_flush_all();
    for id in moved {
        mnt_note(&ns, id, notify::FS_MNT_ATTACH | notify::FS_MNT_DETACH);
    }
    Ok(())
}

// ---- はなれたマウントと、マウントを移す・印を変える (新しい mount の API: newmount.rs) ----

/// はなれたマウントの木 (fsmount と open_tree の OPEN_TREE_CLONE: Linux の無名のマウントの namespace)。根のマウントと、
/// いっしょに写した下のもの (target は根からの相対。根は "")。口 (O_PATH の fd) が閉じたら捨てる
struct Detached {
    /// 無名の namespace の番号 (Linux の alloc_mnt_ns の MNT_NS_ANON も番号を 1 つ使う)
    ns: u64,
    mounts: Vec<Mount>,
    file: Option<alloc::rc::Weak<crate::cell::RefCell<crate::file::OpenFile>>>,
}

static DETACHED: Bkl<alloc::collections::BTreeMap<u32, Detached>> = Bkl::new(alloc::collections::BTreeMap::new());

/// はなれたマウントの根のパス (先頭が NUL: ふつうのパスにはないので、覚えやマウントの表とまざらない)。中のものはその下
pub fn detached_path(id: u32) -> String {
    alloc::format!("\0mnt:{}", id)
}

/// path がはなれたマウントの中なら、その番号
pub fn detached_id(path: &str) -> Option<u32> {
    home::head(path).0.strip_prefix("\0mnt:")?.parse().ok()
}

/// 口が閉じたはなれたマウントを捨てる (Linux の FMODE_NEED_UNMOUNT の dissolve_on_fput)
fn detached_sweep() {
    DETACHED.get().retain(|_, d| d.file.as_ref().is_none_or(|w| w.strong_count() > 0));
}

/// 作ったファイルシステムの根を、はなれたマウントに (fsmount)。番号を返す
pub fn detached_new(root: InodeRef, source: &str, fstype: &str, ro: bool, attrs: u32) -> u32 {
    detached_sweep();
    note_attrs(attrs, &root);
    let id = new_mnt_id();
    let m = Mount { id, at: (0, 0), on: None, root, root_path: "/".into(), source: source.into(), target: String::new(), fstype: fstype.into(), ro, attrs, locked: 0, below: 0 };
    DETACHED.get().insert(id, Detached { ns: crate::ns::next_id(), mounts: alloc::vec![m], file: None });
    id
}

/// はなれたマウントの口 (閉じたら捨てる)
pub fn detached_file(id: u32, f: &crate::file::FileRef) {
    if let Some(d) = DETACHED.get().get_mut(&id) {
        d.file = Some(Rc::downgrade(f));
    }
}

/// path (たどったあと) とその inode を写した、はなれたマウント (open_tree の OPEN_TREE_CLONE: Linux の open_detached_copy。
/// bind と同じく、もと・種類・印・読むだけはふくむマウントのもの)。recursive (AT_RECURSIVE) なら下のマウントも
pub fn detached_clone(path: &str, ino: InodeRef, recursive: bool) -> Result<u32, i64> {
    if detached_id(path).is_some() {
        return Err(crate::why::inval());
    }
    check_mnt(path)?;
    detached_sweep();
    let (root_path, source, fstype, attrs, ro, locked) = bind_source(path);
    let id = new_mnt_id();
    let mut mounts = alloc::vec![Mount { id, at: (0, 0), on: None, root: ino, root_path, source, target: String::new(), fstype, ro, attrs, locked, below: 0 }];
    if recursive {
        let ns = current_mnt();
        for m in ns.list.borrow().iter().filter(|m| m.target != path && under(&m.target, path)) {
            let mut c = m.clone();
            c.id = new_mnt_id();
            c.target = below(&m.target, path).into();
            mounts.push(c);
        }
    }
    DETACHED.get().insert(id, Detached { ns: crate::ns::next_id(), mounts, file: None });
    Ok(id)
}

/// はなれたマウント id の木 (statmount の STATMOUNT_BY_FD で見る。target は根からの相対。根が先) と、無名の namespace の番号
pub fn detached_views(id: u32) -> (Vec<MountView>, u64) {
    let d = DETACHED.get();
    let Some(Detached { ns, mounts: ms, .. }) = d.get(&id) else { return (Vec::new(), 0) };
    let parent = |i: usize| containing(ms, &ms[i].target, i).map_or(id, |j| ms[j].id);
    (ms.iter().enumerate().map(|(i, m)| MountView { id: m.id, parent: parent(i), root: m.root.clone(), root_path: m.root_path.clone(), target: m.target.clone(), source: m.source.clone(), fstype: m.fstype.clone(), ro: m.ro, attrs: m.attrs }).collect(), *ns)
}

/// はなれたマウント id を to (たどったあと) に置く (move_mount)。根と to のディレクトリかどうかがちがえば EINVAL
pub fn detached_attach(id: u32, to: &str) -> Result<(), i64> {
    if detached_id(to).is_some() {
        return Err(crate::why::inval());
    }
    check_mnt(to)?;
    let dir = resolve("", to, true)?;
    let is_dir = DETACHED.get().get(&id).ok_or_else(crate::why::inval)?.mounts[0].root.meta().is_dir();
    if is_dir != dir.meta().is_dir() {
        return Err(crate::why::inval());
    }
    let mut d = DETACHED.get().remove(&id).ok_or_else(crate::why::inval)?;
    for (k, m) in d.mounts.iter_mut().enumerate() {
        m.target = join_rel(to, &m.target);
        if k == 0 {
            (m.at, m.on) = (dir.id(), Some(dir.clone()));
        }
    }
    let ns = current_mnt();
    let ids: Vec<u32> = d.mounts.iter().map(|m| m.id).collect();
    ns.list.borrow_mut().extend(d.mounts);
    mounts_changed(&ns);
    for id in ids {
        mnt_note(&ns, id, notify::FS_MNT_ATTACH);
    }
    Ok(())
}

/// ns のプロセスが覚えているパスを f で書きかえる (renamed、pivot_root、move_mount)。変わるものがあるときだけ、ほかの CPU を止めて
/// (大きなロックなしの道は、門を通らずに cwd とパスを読む)
fn rewrite(ns: &MountNs, dirs: &[u8], f: crate::proc::Rename) {
    if crate::proc::rename_paths(ns.id, dirs, f, None) {
        let mut old = Vec::new();
        crate::membarrier::stopped(|| crate::proc::rename_paths(ns.id, dirs, f, Some(&mut old)));
    }
}

/// 覚えているパス p (先頭の / はなくても) を、読む人の根 (chroot) からのパスに (Linux の d_path: /proc の fd、cwd、root、exe、maps)。根の
/// 外のものは、はじめの根から
pub fn seen(p: &str) -> String {
    let p = p.trim_start_matches('/');
    // もうない namespace のものは、そのマウントの根から (つながる先がない)
    if matches!(World::of(p), (World::Gone(_), _)) {
        return seat(p, |s| alloc::format!("/{}", s.rel));
    }
    let root = &crate::proc::current().files().root;
    alloc::format!("/{}", if p.starts_with('\0') == root.starts_with('\0') && under(p, root) { below(p, root) } else { home::plain(p) })
}

/// マウントの根 from を、その下のマウントごと to へ移す (move_mount と mount(2) の MS_MOVE: Linux の do_move_mount)。
/// from がマウントの根でなければ EINVAL、to が from の下なら ELOOP、ディレクトリかどうかがちがえば EINVAL。その
/// namespace のプロセスが覚えている文字も (from の下は to の下へ: rewrite)
pub fn move_mount(from: &str, to: &str) -> Result<(), i64> {
    if detached_id(to).is_some() {
        return Err(crate::why::inval());
    }
    check_mnt(from)?;
    check_mnt(to)?;
    let ns = current_mnt();
    let i = {
        let l = ns.list.borrow();
        let top = resolve("", from, false)?;
        l.iter().rposition(|m| m.target == from && m.root.id() == top.id()).filter(|_| !from.is_empty()).ok_or_else(crate::why::inval)?
    };
    let dir = resolve("", to, true)?;
    if ns.list.borrow()[i].root.meta().is_dir() != dir.meta().is_dir() {
        return Err(crate::why::inval());
    }
    if under(to, from) {
        return Err(-ELOOP);
    }
    let (top, top_root) = {
        let l = ns.list.borrow();
        (l[i].id, l[i].root.id())
    };
    let mut there = Vec::new();
    {
        let mut l = ns.list.borrow_mut();
        let (mut kept, mut moved) = (Vec::new(), Vec::new());
        for (k, m) in core::mem::take(&mut *l).into_iter().enumerate() {
            if k == i || (m.target != from && under(&m.target, from)) {
                moved.push((k == i, m));
            } else {
                kept.push(m);
            }
        }
        for (root, m) in moved.iter_mut() {
            m.target = join_rel(to, below(&m.target, from));
            if *root {
                (m.at, m.on) = (dir.id(), Some(dir.clone()));
            }
            there.push(m.root.id().0);
        }
        kept.extend(moved.into_iter().map(|(_, m)| m));
        kept.sort_by_key(|m| if m.target.is_empty() { 0 } else { m.target.split('/').count() });
        *l = kept;
    }
    // from そのものは、動かしたマウントの根だけ (かぶせる前のディレクトリにいる人は、そのまま)
    rewrite(&ns, &[], &|p, id, _| {
        let t = p.trim_start_matches('/');
        if !under(t, from) || id.is_some_and(|i| if t == from { i != top_root } else { !there.contains(&i.0) }) {
            return None;
        }
        let to = join_rel(to, below(t, from));
        Some(if t.len() < p.len() { alloc::format!("/{}", to) } else { to })
    });
    mounts_changed(&ns);
    // 動かしたのは上のマウントだけ (下のものは親ごと)
    mnt_note(&ns, top, notify::FS_MNT_ATTACH | notify::FS_MNT_DETACH);
    Ok(())
}

/// path (たどったあと) がマウントの根なら (根の inode, 種類) (fspick と mount_setattr: Linux の path_mounted)
pub fn mount_root(path: &str) -> Option<(InodeRef, String)> {
    if let Some(id) = detached_id(path) {
        let d = DETACHED.get();
        let m = d.get(&id)?.mounts.first()?;
        return (path == detached_path(id)).then(|| (m.root.clone(), m.fstype.clone()));
    }
    let (World::Live(ns), path) = World::of(path) else { return None };
    if path.is_empty() {
        return Some(match &*ns.top.borrow() {
            Some(t) => (t.root.clone(), t.fstype.clone()),
            None => (root_of(&ns), ROOT_INFO.get().1.clone()),
        });
    }
    let l = ns.list.borrow();
    l.iter().rposition(|m| m.target == path).map(|i| (l[i].root.clone(), l[i].fstype.clone()))
}

/// マウントの根 path の印を変える (mount_setattr: set を足して clr を外す。ATTR_RDONLY は読むだけ)。recursive なら下の
/// マウントも。根でなければ EINVAL、外せない印 (Mount::locked) が外れるなら、どれも変えずに EPERM
pub fn set_mount_attrs(path: &str, set: u32, clr: u32, recursive: bool) -> Result<(), i64> {
    check_mnt(path)?;
    let want = |m: &Mount| ((m.attrs | if m.ro { ATTR_RDONLY } else { 0 }) & !clr) | set;
    // 先にみな見て (写しで)、だめなものがなければ変える (Linux の mount_setattr_prepare)
    let check = |m: &Mount| m.clone().set_attrs(want(m));
    let apply = |m: &mut Mount| {
        let a = want(m);
        let _ = m.set_attrs(a);
    };
    let ns = current_mnt();
    if let Some(id) = detached_id(path) {
        if path != detached_path(id) {
            return Err(crate::why::inval());
        }
        let d = DETACHED.get();
        let t = d.get_mut(&id).ok_or_else(crate::why::inval)?;
        let n = if recursive { t.mounts.len() } else { 1 };
        t.mounts.iter().take(n).try_for_each(check)?;
        t.mounts.iter_mut().take(n).for_each(apply);
        return Ok(());
    }
    let below = |m: &Mount| m.target != path && under(&m.target, path);
    if recursive {
        ns.list.borrow().iter().filter(|m| below(m)).try_for_each(check)?;
    }
    if path.is_empty() {
        let mut top = ns.top.borrow_mut();
        let t = top.get_or_insert_with(|| first_root(&ns));
        check(t)?;
        apply(t);
    } else {
        let mut l = ns.list.borrow_mut();
        let i = l.iter().rposition(|m| m.target == path).ok_or_else(crate::why::inval)?;
        check(&l[i])?;
        apply(&mut l[i]);
    }
    if recursive {
        let mut l = ns.list.borrow_mut();
        for m in l.iter_mut().filter(|m| below(m)) {
            apply(m);
        }
    }
    mounts_changed(&ns);
    Ok(())
}

/// ファイルシステム fs を読むだけに / 書けるように (fsconfig の ro と RECONFIGURE: Linux の reconfigure_super の SB_RDONLY)。
/// どのマウントからも
pub fn set_sb_ro(fs: usize, ro: bool) {
    if ro {
        SB_RO.get().insert(fs);
    } else {
        SB_RO.get().remove(&fs);
    }
    // どの namespace の表のものも、全体の版で古くなる
    mounts_changed(&current_mnt());
}

/// 装置のないファイルシステム name があるか (fsopen: なければ ENODEV)
pub fn has_filesystem(name: &str) -> bool {
    name == "tmpfs" || find_fs(name).is_ok()
}

/// path (先頭 / なし、たどったあと) をふくむマウントの、マウント先のパスと根 (open_by_handle_at が、そのファイル
/// システムでハンドルを解く)
pub fn mount_root_of(path: &str) -> Option<(String, InodeRef)> {
    // はなれたマウントの木は、その根から (下のものも、もとのファイルシステムのもの)
    if let Some(id) = detached_id(path) {
        return DETACHED.get().get(&id).and_then(|d| d.mounts.first()).map(|m| (detached_path(id), m.root.clone()));
    }
    let (World::Live(ns), p) = World::of(path) else { return None };
    let far = |t: &str| if home::split(path).is_some() { home::mark(ns.id, t) } else { t.into() };
    let l = ns.list.borrow();
    Some(match containing(&l, p, l.len()) {
        Some(i) => (far(&l[i].target), l[i].root.clone()),
        None => (far(""), root_of(&ns)),
    })
}

/// path (先頭 / なし、たどったあと) をふくむマウントの番号と、path がそのマウントの根か (statx の stx_mnt_id と
/// STATX_ATTR_MOUNT_ROOT、fdinfo の mnt_id)。いまのプロセスの表で
pub fn mount_of(path: &str) -> (u64, bool) {
    seat(path, |s| (s.id, s.rel.is_empty()))
}

/// mountinfo と /proc/mounts の名前の書き方 (Linux の mangle と seq_path: 空白、タブ、改行、\ を 8 進に。もとと種類は # も)
fn mangle(s: &str, hash: bool) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            ' ' | '\t' | '\n' | '\\' => o.push_str(&alloc::format!("\\{:03o}", c as u32)),
            '#' if hash => o.push_str("\\043"),
            _ => o.push(c),
        }
    }
    o
}

/// /proc/PID/mountinfo (Linux の show_mountinfo): ns の表を、root (先頭 / なし。chroot の根: "" はルート) から見たもの。
///   番号 親の番号 major:minor 根 マウント先 マウントの印 - 種類 もと ファイルシステムの印
/// 親は、マウント先をふくむ前のマウント (なければルートのマウント。ルートの親は自分)。伝わり方 (shared: など) は、aios の
/// マウントはいつも private なので出さない。印は rw か ro と relatime (Linux の既定) だけ (nosuid などはまだ見ていない)。
/// root の外にあるマウントは出さない (Linux の seq_path_root の SEQ_SKIP)
pub fn mountinfo_text_of(ns: Option<Rc<MountNs>>, root: &str) -> String {
    let ns = ns.unwrap_or_else(init_mnt);
    let l = ns.list.borrow();
    let shown = |target: &str| -> Option<String> {
        if !under(target, root) {
            return None;
        }
        let rel = if root.is_empty() { target } else { target[root.len()..].trim_start_matches('/') };
        Some(alloc::format!("/{}", mangle(rel, false)))
    };
    let line = |id: u32, parent: u32, dev: (u32, u32), root_path: &str, point: &str, ro: bool, attrs: u32, fs: usize, fstype: &str, source: &str| {
        let sb = if sb_ro(fs) { "ro" } else { "rw" };
        alloc::format!("{} {} {}:{} {} {} {} - {} {} {}{}\n", id, parent, dev.0, dev.1, mangle(root_path, false), point, mnt_opts(ro, attrs), mangle(fstype, true), mangle(source, true), sb, fs_opts(fs))
    };
    let mut s = String::new();
    let rid = ns.root_id.get();
    if let Some(p) = shown("").filter(|_| !null_covered(&ns)) {
        match &*ns.top.borrow() {
            Some(t) => s.push_str(&line(rid, rid, fs_dev(t.root.id().0), &t.root_path, &p, t.ro, t.attrs, t.root.id().0, &t.fstype, &t.source)),
            None => {
                let (src, ty) = ROOT_INFO.get().clone();
                let fs = ROOT.get().as_ref().map_or(0, |r| r.id().0);
                s.push_str(&line(rid, rid, fs_dev(fs), "/", &p, false, 0, fs, &ty, &src));
            }
        }
    }
    for (i, m) in l.iter().enumerate() {
        let Some(p) = shown(&m.target) else { continue };
        let parent = containing(&l, &m.target, i).map_or(rid, |j| l[j].id);
        s.push_str(&line(m.id, parent, fs_dev(m.root.id().0), &m.root_path, &p, m.ro, m.attrs, m.root.id().0, &m.fstype, &m.source));
    }
    s
}

/// からっぽの namespace の根 (nullfs) に、ほかのものをかぶせたか: 中のプロセスは、かぶせたものに chroot していて、下の
/// nullfs は見えない (aios の / は、いつもいちばん上のもの)
fn null_covered(ns: &MountNs) -> bool {
    ns.top.borrow().as_ref().is_some_and(|t| crate::nullfs::is(&t.root)) && ns.list.borrow().iter().any(|m| m.target.is_empty())
}

/// /proc/mounts (いまの表)
pub fn mounts_text() -> String {
    mounts_text_of(crate::proc::current_mnt())
}

/// /proc/PID/mounts (ns の表。None ははじめのもの)
pub fn mounts_text_of(ns: Option<Rc<MountNs>>) -> String {
    let ns = ns.unwrap_or_else(init_mnt);
    // 印は Linux の show_vfsmnt: マウントの印 (rw か ro、nosuid ...、relatime) とファイルシステムのオプション
    let opts = |ro: bool, attrs: u32, fs: usize| alloc::format!("{}{}", mnt_opts(ro || sb_ro(fs), attrs), fs_opts(fs));
    let (src, ty, o) = match &*ns.top.borrow() {
        Some(t) => (t.source.clone(), t.fstype.clone(), opts(t.ro, t.attrs, t.root.id().0)),
        None => {
            let (s, t) = ROOT_INFO.get().clone();
            (s, t, opts(false, 0, ROOT.get().as_ref().map_or(0, |r| r.id().0)))
        }
    };
    let mut s = if null_covered(&ns) { String::new() } else { alloc::format!("{} / {} {} 0 0\n", mangle(&src, true), mangle(&ty, true), o) };
    for m in ns.list.borrow().iter() {
        let o = opts(m.ro, m.attrs, m.root.id().0);
        s.push_str(&alloc::format!("{} /{} {} {} 0 0\n", mangle(&m.source, true), mangle(&m.target, false), mangle(&m.fstype, true), o));
    }
    s
}

/// マウントしているすべてのファイルシステムを書き出す (sync)
pub fn sync_all() {
    // MAP_SHARED で書いたページを先にファイルへ
    crate::vm::sync_shared(false);
    let _ = sync_roots();
}

/// 電源を切る前に (sync_all のあと): どのファイルシステムも、きれいに止めた印をつける
pub fn settle_all() {
    let mut seen = alloc::collections::BTreeSet::new();
    for r in all_roots() {
        if seen.insert(r.id().0) {
            r.settle();
        }
    }
}

/// マウントしているファイルシステムの根 (どの namespace のものも。同じものが何度も入っていることがある)
fn all_roots() -> Vec<InodeRef> {
    let mut roots: Vec<InodeRef> = ROOT.get().iter().cloned().collect();
    let mut tables = alloc::vec![init_mnt()];
    tables.extend(ALL_MNT.get().iter().filter_map(|w| w.upgrade()));
    for t in tables {
        roots.extend(t.top.borrow().iter().map(|m| m.root.clone()));
        roots.extend(t.list.borrow().iter().map(|m| m.root.clone()));
    }
    roots
}

/// まだディスクに書いていないものと、いま書いているもの (バイト。/proc/meminfo の Dirty と Writeback): マウントして
/// いるファイルシステムごとに 1 度 (同じものの bind マウントや、ほかの namespace のものは数えなおさない)
pub fn dirty_bytes() -> (u64, u64) {
    let mut seen = alloc::collections::BTreeSet::new();
    let (mut d, mut w) = (0, 0);
    for r in all_roots() {
        if seen.insert(r.id().0) {
            let (a, b) = r.fs_dirty();
            d += a;
            w += b;
        }
    }
    (d, w)
}

/// 書き出しにしくじったファイルシステム (根の id().0) と errno
pub type SyncErrors = Vec<(usize, i64)>;

/// マウントしているファイルシステムの根に sync (書き出し) をたのむ (同じファイルシステムは 1 度)。しくじったものを返す
fn sync_roots() -> SyncErrors {
    let mut seen = alloc::collections::BTreeSet::new();
    let mut errs = Vec::new();
    for r in all_roots() {
        let id = r.id().0;
        if seen.insert(id)
            && let Err(e) = r.sync()
        {
            println!("sync: error {}", e);
            errs.push((id, e));
        }
    }
    errs
}

/// sync_all を、書き出しがディスクを眠って待つようにして (fsync、sync、syncfs、RWF_SYNC、reboot: システムコールの
/// いちばん外から。ほかのプロセスはそのあいだも動く。前は書き終わるまで大きなロックを持って回っていた)。
/// しくじったファイルシステムを返す (fsync などは、そのファイルのものならエラーに: sync_error)
pub fn sync_all_wait() -> SyncErrors {
    let sleep = crate::proc::try_current().is_some() && crate::smp::holding();
    crate::vm::sync_shared(sleep);
    if sleep { crate::proc::flush_sleepable(sync_roots) } else { sync_roots() }
}

/// ino のファイルシステムだけを書いて待つ (ino.sync_alone() のとき。待ちかたは sync_all_wait と同じ): tmpfs や速いディスクの
/// ファイルの fsync が、遅いディスクの書き残しを待たないように。file が Some(datasync) なら、そのファイルの fsync か fdatasync
/// (ほかのファイルの中身は待たない)
pub fn sync_one_wait(ino: &InodeRef, file: Option<bool>) -> Result<(), i64> {
    let sleep = crate::proc::try_current().is_some() && crate::smp::holding();
    crate::vm::sync_shared(sleep);
    let sync = || match file {
        Some(data) => ino.sync_this(data),
        None => ino.sync(),
    };
    if sleep { crate::proc::flush_sleepable(sync) } else { sync() }
}

/// ino のファイルシステムの書き出しがしくじっていれば、その errno (sync_all_wait の答えから)。
/// aios がえらんだちがい (fsync-error-sticky): 書けなかったページは捨てずに書いていない印をのこし (extfs の flush が
/// 印を戻す)、次の書き出しでまた書く。なので、書けるまで fsync はいつもエラーを返し、書けたら 0。Linux は
/// しくじったページを書いたことにして、エラーは開いたものごとに 1 度だけ知らせる (errseq: やりなおしの fsync は 0
/// なのに、データはディスクにない)
pub fn sync_error(ino: &InodeRef, errs: &SyncErrors) -> Result<(), i64> {
    let id = ino.id().0;
    errs.iter().find(|e| e.0 == id).map_or(Ok(()), |e| Err(e.1))
}

/// 次に暇なときに書き出す時刻 (ticks)
static NEXT_IDLE_SYNC: Bkl<u64> = Bkl::new(0);

/// することがないとき (スケジューラから): 1 秒ごとに書き出す (書き出しのスレッドに頼む。まだいなければここで)
pub fn idle_sync() {
    let now = crate::timer::ticks();
    if now >= *NEXT_IDLE_SYNC.get() {
        *NEXT_IDLE_SYNC.get() = now + crate::timer::HZ;
        if !kick_flusher() {
            sync_all();
        }
    }
}

/// 書き出しのスレッド (flusher) の pid。0 ならまだいない (起動のとちゅう: 書き出しは頼んだところで)
static FLUSHER: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// 書き出しのスレッドへの頼み (もう 1 回まわす)
static FLUSH_WANTED: Bkl<bool> = Bkl::new(false);

// [lockless]
fn flusher_chan() -> usize {
    &FLUSHER as *const _ as usize
}

/// 大きなロックなしの道が書き出しを頼んだ印 (FLUSH_WANTED は大きなロックのもの)
static FLUSH_WANTED_FAST: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// 大きなロックなしの道から、書き出しのスレッドを起こす (smp::defer_wake: 次に大きなロックを放すものが起こす。眠って
/// いれば次の回を始める。書いている途中なら、印を見て、その回のあとに眠らずにもう 1 回)
// [lockless]
pub fn kick_flusher_lockless() {
    FLUSH_WANTED_FAST.store(true, core::sync::atomic::Ordering::SeqCst);
    crate::smp::defer_wake(flusher_chan());
}

/// 書き出しのスレッドが始めた回と、終えた回の数 (balance_dirty が待つ)
static FLUSH_PASSES: Bkl<(u64, u64)> = Bkl::new((0, 0));

pub fn flush_done_chan() -> usize {
    &FLUSH_PASSES as *const _ as usize
}

/// いまのスレッドに、システムコールの終わりで書き出しを待たせる印をつける (書き出しのスレッドが追いつかないほど書いた。
/// ext4 の maybe_flush から)。カーネルのスレッドは待たない
pub fn throttle_me() {
    if let Some(p) = crate::proc::try_current()
        && !p.kthread
    {
        p.dirtied = true;
    }
}

/// システムコールの終わり (trap.rs。何も借りていない) で、印 (throttle_me) のついたスレッドを、書き出しのスレッドが
/// 次の回を終えるまで眠らせる (Linux の balance_dirty_pages: 書く速さをディスクに合わせる。待つのはたくさん書いた
/// ものだけで、ほかは止まらない)。待たないと、スレッドが書いているあいだにたまるものに上限がない (書けないページは
/// キャッシュから捨てられず、メモリがなくなる)。シグナルが来るか 1 秒で、待つのをやめる
pub fn balance_dirty() {
    let p = crate::proc::current();
    p.dirtied = false;
    // いま書いている回は、印をつけるまでに書いたものを入れていないかもしれない: その次の回が終わるまで
    let target = FLUSH_PASSES.get().0 + 1;
    if !kick_flusher() {
        return;
    }
    let deadline = crate::timer::ticks() + crate::timer::HZ;
    while FLUSH_PASSES.get().1 < target {
        if !matches!(crate::proc::sleep_until(flush_done_chan(), deadline), Ok(true)) {
            break;
        }
    }
}

/// 書き出しのスレッドを作る (init のあと: pid 2。Linux の kthreadd と同じところ)
pub fn start_flusher() {
    match crate::proc::kthread(b"flush", flusher) {
        Some(pid) => FLUSHER.store(pid, core::sync::atomic::Ordering::Relaxed),
        None => println!("vfs: no flush thread (writes go to the disk from the writers)"),
    }
}

/// いまのスレッドは書き出しのスレッドか (すぐでなくてよい書き出し)
pub fn in_flusher() -> bool {
    let f = FLUSHER.load(core::sync::atomic::Ordering::Relaxed);
    f != 0 && crate::proc::try_current().is_some_and(|p| p.pid == f)
}

/// 書き出しのスレッドに頼む (大きなロックを持って)。いなければ false (呼ぶ側が自分で書く)。書き出しのスレッドの中
/// (sync_shared がファイルに書くときの maybe_flush) からは、頼まずに true (このあとすぐ自分で書く)
pub fn kick_flusher() -> bool {
    let f = FLUSHER.load(core::sync::atomic::Ordering::Relaxed);
    if f == 0 || !crate::smp::holding() {
        return false;
    }
    if crate::proc::try_current().is_some_and(|p| p.pid == f) {
        return true;
    }
    if !core::mem::replace(FLUSH_WANTED.get(), true) {
        crate::proc::wakeup(flusher_chan());
    }
    true
}

/// メモリが足りない: 急がないもの (ext4 の、時刻だけの変わったところ) も、次の回でみな書き出してもらう
static CLEAN_WANTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// kick_flusher の、メモリが足りないときの (書いていないものは捨てられない)
pub fn kick_flusher_clean() -> bool {
    CLEAN_WANTED.store(true, core::sync::atomic::Ordering::Relaxed);
    kick_flusher()
}

/// いまの回は、急がないものもみな書くか (書き出しのスレッドが見る)
pub fn clean_wanted() -> bool {
    *CLEAN_NOW.get()
}
static CLEAN_NOW: Bkl<bool> = Bkl::new(false);

/// 書き出しのスレッド (Linux の jbd2 の kjournald2 と、writeback の flush にあたる)。ext4 の maybe_flush (たまった、
/// 5 秒たった) と idle_sync (暇なとき 1 秒ごと) に頼まれるか、5 秒たつと (Linux のコミットの間隔: 大きなロックなしの
/// pwrite や MAP_SHARED で書いたものも、暇がなくても 5 秒のうちに) sync_all_wait で書き出す: ディスクを待つあいだは
/// 眠り、大きなロックと ext4 のロックはほかが使う。前は書く人のシステムコールの中と、スケジューラの暇なときのループで、
/// ロックを持ったままディスクを回って待っていた (書く人はそのあいだ止まり、ほかの CPU も大きなロックを待った)
extern "C" fn flusher() -> ! {
    use crate::smp::{Cause, SWITCHES};
    use core::sync::atomic::Ordering::Relaxed;
    loop {
        *FLUSH_WANTED.get() = false;
        FLUSH_WANTED_FAST.store(false, core::sync::atomic::Ordering::SeqCst);
        *CLEAN_NOW.get() = CLEAN_WANTED.swap(false, Relaxed);
        FLUSH_PASSES.get().0 += 1;
        // 1 回ぶんの、大きなロックを持っていた時間を /proc/bkl の (kernel thread) に (trap.rs の例外 1 つと同じ数え方)
        let t0 = crate::smp::timed_now();
        crate::smp::seg_begin(&Cause::Kthread, t0);
        let sw = SWITCHES.load(Relaxed);
        let _ = sync_all_wait();
        let slept = SWITCHES.load(Relaxed) != sw;
        let t1 = crate::smp::timed_now();
        crate::smp::account(Cause::Kthread, t1.saturating_sub(t0), slept, t1);
        FLUSH_PASSES.get().1 += 1;
        crate::proc::wakeup(flush_done_chan());
        // 書いているあいだに頼まれていれば、すぐもう 1 回
        if !*FLUSH_WANTED.get() && !FLUSH_WANTED_FAST.load(core::sync::atomic::Ordering::SeqCst) {
            let _ = crate::proc::sleep_until(flusher_chan(), crate::timer::ticks() + 5 * crate::timer::HZ);
        }
    }
}

/// マウント先ならかぶせたものの根に置きかえる
pub fn cross(i: InodeRef) -> InodeRef {
    cross_in(&current_mnt(), i)
}

/// w (たどったあとのパス) のところで引いた i が、マウント先ならかぶせたものの根に: w が印つきなら、はなれたマウントの木か、
/// その namespace の表で (もうない namespace なら、下のマウントへは行けない: Linux の umount_tree がみなはずす)
pub fn cross_by(w: &str, i: InodeRef) -> InodeRef {
    if !w.starts_with('\0') {
        return cross(i);
    }
    if let Some(id) = detached_id(w) {
        return DETACHED.get().get(&id).map_or(i.clone(), |d| cross_list(&d.mounts, i));
    }
    match World::of(w).0 {
        World::Live(ns) => cross_in(&ns, i),
        World::Gone(_) => i,
    }
}

/// パスの印 h (home::head) のところのディレクトリ: "" はいまの namespace の根、ほかはその namespace の根か、はなれたマウントの根
fn head_dir(h: &str) -> Result<InodeRef, i64> {
    if h.is_empty() {
        return Ok(cross(root()));
    }
    if let Some(id) = detached_id(h) {
        return DETACHED.get().get(&id).map(|d| d.mounts[0].root.clone()).ok_or(-ENOENT);
    }
    match World::of(h).0 {
        World::Live(ns) => Ok(cross_in(&ns, root_of(&ns))),
        World::Gone(_) => Err(-ENOENT),
    }
}

/// マウントの namespace ns (番号) の人の、たどったあとのパス path (先頭 / なし) のディレクトリ。ほかのプロセスの
/// 根を引くため: リンクはもうなく、通ってよいかも見ない (Linux は dentry を持っている)
pub fn dir_in(ns: u64, path: &str) -> Result<InodeRef, i64> {
    let cur = inode_noperm(&home::here(ns, path))?;
    if !cur.meta().is_dir() {
        return Err(-ENOTDIR);
    }
    Ok(cur)
}

fn cross_in(ns: &MountNs, i: InodeRef) -> InodeRef {
    cross_list(&ns.list.borrow(), i)
}

fn cross_list(l: &[Mount], mut i: InodeRef) -> InodeRef {
    if l.is_empty() {
        return i;
    }
    // かぶせたものの根がまたマウント先なら、その上へ (重ねたマウント)。同じディレクトリに bind したときなどに
    // 回りつづけないよう、1 つのマウントは 1 回だけ (使った印は、はじめの 64 個はビットで、先は Vec で)
    let (mut used, mut more) = (0u64, Vec::new());
    while let Some(k) = (0..l.len()).rev().find(|&k| l[k].at == i.id() && if k < 64 { used >> k & 1 == 0 } else { !more.contains(&k) }) {
        if k < 64 {
            used |= 1 << k;
        } else {
            more.push(k);
        }
        i = l[k].root.clone();
    }
    i
}

/// cwd (先頭 / なし) を基準に path を絶対化し、. と .. を畳む
pub fn normalize(cwd: &str, path: &str) -> String {
    normal(cwd, path, false).unwrap_or_default()
}

/// normalize の中身。simple なら、path が simple (下の) でなければ None。1 つの String に足していき (.. はうしろの
/// 要素を切る)、要素はバイトで分ける (stat や open のたびに通るので、Vec と join も、str の split もしない)
fn normal(cwd: &str, path: &str, simple: bool) -> Option<String> {
    let mut out = String::new();
    normal_into(&mut out, cwd, path, simple).then_some(out)
}

/// normal と同じものを out に (out は空にしてから。覚えを引くだけのときに、使いまわしの入れものに作る: cached_at_by)
fn normal_into(out: &mut String, cwd: &str, path: &str, simple: bool) -> bool {
    out.clear();
    // 名前のあとの .. や、最後の / と /. のあるパスは、文字の上で畳むと Linux とちがう (c/../d は c がなくても
    // d になり、a/ は a がファイルでも通る)。"." だけも: そのディレクトリを通れること (Linux はどの名前の前にも
    // may_lookup をする。. でも)
    if simple && (path == "." || (path.len() > 1 && (path.ends_with('/') || path.ends_with("/.")))) {
        return false;
    }
    // chroot: / はプロセスのルートから始まり、.. はルートより上に出ない
    let root = crate::proc::current_root();
    let base = if path.starts_with('/') { root.as_str() } else { cwd };
    let inside = !root.is_empty() && (base == root || base.starts_with(&(root.clone() + "/")));
    // 印のあるパスは、印のところより上へ出ない
    let floor = if inside { root.split('/').filter(|c| !c.is_empty()).count() } else { base.starts_with('\0') as usize };
    out.reserve(base.len() + path.len() + 1);
    let mut depth = 0;
    for (k, part) in [base, path].into_iter().enumerate() {
        let mut named = false;
        for c in part.as_bytes().split(|&b| b == b'/') {
            match c {
                b"" | b"." => {}
                b".." => {
                    if simple && k == 1 && named {
                        return false;
                    }
                    if depth > floor {
                        out.truncate(out.rfind('/').unwrap_or(0));
                        depth -= 1;
                    }
                }
                c => {
                    if !out.is_empty() {
                        out.push('/');
                    }
                    // '/' で分けたところは文字の境目
                    out.push_str(unsafe { core::str::from_utf8_unchecked(c) });
                    depth += 1;
                    named = true;
                }
            }
        }
    }
    true
}

/// path をたどって (正規化済みパス, inode) を返す。
/// 途中のリンクは常に、最後のリンクは follow のときだけたどる
/// ino (属性 m) に want (R/W/X) ができるか: ファイルシステムの許し (Inode::permission) か、mode と持ち主で
/// (Linux の inode_permission)
pub fn may(ino: &InodeRef, m: &Meta, cred: &crate::cred::Cred, want: u32) -> Result<(), i64> {
    match ino.permission(m, cred, want) {
        Some(r) => r,
        None => cred.check(m, want),
    }
}

pub fn lookup(cwd: &str, path: &str, follow: bool) -> Result<(String, InodeRef), i64> {
    lookup_by(cwd, path, follow, |w, i| (w.to_string(), i.clone()))
}

/// lookup の答えを f (たどったパス, inode) で。パスのいらないもの (resolve) は、覚えのパスを写さない。
/// 相対のパスは Linux と同じく cwd (基準のディレクトリ) から先だけを通れればよい: 根からたどって (覚えも根からの
/// もの) cwd より上で EACCES になったときだけ、cwd の inode (許可を見ずに) から 1 つずつたどりなおす (lookup_resolve)
fn lookup_by<T>(cwd: &str, path: &str, follow: bool, f: impl Fn(&str, &InodeRef) -> T) -> Result<T, i64> {
    match lookup_by_root(cwd, path, follow, &f) {
        Err(e) if e == -crate::cred::EACCES && !cwd.is_empty() && !cwd.starts_with('\0') && !path.starts_with('/') => {
            let start = (inode_noperm(cwd)?, cwd.to_string());
            let (w, i) = found(lookup_resolve(start, path, follow, 0, false)?)?;
            Ok(f(&w, &i))
        }
        r => r,
    }
}

/// path (先頭 / なし、たどったあとのもの: cwd や開いているディレクトリのパス) の inode を、通れるかを見ずに (Linux の cwd
/// と開いているディレクトリは、上のディレクトリを通れなくても使える)
fn inode_noperm(path: &str) -> Result<InodeRef, i64> {
    let (h, rest) = home::head(path);
    crate::proc::io_restart(|| {
        let mut cur = head_dir(h)?;
        for c in rest.split('/').filter(|c| !c.is_empty()) {
            cur = cross_by(h, cur.lookup(c)?);
        }
        Ok(cur)
    })
}

/// 消したディレクトリの数 (1 から。rmdir と、rename で上書きしたディレクトリ)。getcwd が、cwd をたしかめてから
/// ディレクトリが消えたかを見る (proc::Files の cwd_seen)
static DIRS_GONE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

// [lockless]
pub fn dirs_gone() -> u64 {
    DIRS_GONE.load(core::sync::atomic::Ordering::Acquire)
}

/// ディレクトリを消した (リンクが 0 になった)
pub fn dir_gone() {
    DIRS_GONE.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
}

/// いまのディレクトリ (パス cwd) の inode。上のディレクトリを通れなくても (Linux の cwd の dentry)
pub fn cwd_inode(cwd: &str) -> Result<InodeRef, i64> {
    if let Some(i) = dead_cwd(cwd) {
        return Ok(i);
    }
    // 印つき (ほかの namespace、はなれたマウント) なら、持っている inode (namespace がもうなくても)
    if cwd.starts_with('\0') {
        let f = crate::proc::current().files();
        return f.cwd_ino.clone().filter(|_| f.cwd == cwd).map_or_else(|| inode_noperm(cwd), Ok);
    }
    match resolve("", cwd, true) {
        Err(e) if e == -crate::cred::EACCES => inode_noperm(cwd),
        r => r,
    }
}

fn lookup_by_root<T>(cwd: &str, path: &str, follow: bool, f: &impl Fn(&str, &InodeRef) -> T) -> Result<T, i64> {
    let _p = crate::debug::span("vfs:lookup");
    if path.is_empty() {
        return Err(-ENOENT);
    }
    // 印のある根からは、その inode から 1 つずつ。failfs の根からは、絶対パスはみな EOPNOTSUPP (Linux の failfs_permission: 根を通れない)
    if path.starts_with('/') && crate::proc::far_root() {
        let (w, i, _) = proc_root()?;
        let (w, i) = found(lookup_resolve((i, w), path, follow, 0, false)?)?;
        return Ok(f(&w, &i));
    }
    // 印のあるパス (ほかの namespace、はなれたマウント) は、印のところから 1 つずつ (覚えない)
    if path.starts_with('\0') {
        let (h, rest) = home::head(path);
        let at = head_dir(h)?;
        if rest.is_empty() {
            return Ok(f(h, &at));
        }
        let (w, i) = found(lookup_resolve((at, h.to_string()), rest, follow, 0, false)?)?;
        return Ok(f(&w, &i));
    }
    // 消したディレクトリと、印のあるディレクトリからは、その inode から
    if !path.starts_with('/') && (cwd.starts_with('\0') || cwd.ends_with(DELETED) && dead_cwd(cwd).is_some()) {
        let (w, i) = found(lookup_resolve((cwd_inode(cwd)?, cwd.to_string()), path, follow, 0, false)?)?;
        return Ok(f(&w, &i));
    }
    // 文字の上で畳むと Linux とちがうパス (normal) は、1 つずつたどる (覚えない)。畳んだパスは使いまわしの
    // 入れもの (NORM) に作り、覚えにあれば鍵を作らずに答える (なかったときだけ、写して鍵にする)
    // (覚えを捨てるのは先に: inode を捨てると ext4 の後片づけが動くので、NORM を作ってから使うまでのあいだには何もしない)
    let cache = PATHS.get();
    if PATHS_ALL.swap(false, core::sync::atomic::Ordering::Relaxed) {
        let old = core::mem::take(cache);
        drop(old);
    }
    let norm = NORM.get();
    if !normal_into(norm, cwd, path, true) {
        let start = (cwd_inode(cwd)?, cwd.to_string());
        let (w, i) = found(lookup_resolve(start, path, follow, 0, false)?)?;
        return Ok(f(&w, &i));
    }
    let mnt = current_mnt().id;
    // chroot の中では、/ で始まるリンクを通った覚え (根が本当のルートの人の答え) は使わず、覚えもしない
    let chrooted = crate::proc::chrooted();
    let mut others = false;
    // 通ったところの名前やディレクトリが変わっていれば (版がちがえば)、古い答え: 捨てて引きなおす
    // (捨てるのはここで: inode を捨てると ext4 の後片づけが動くので、ファイルシステムの中ではなく)
    let stale = match cache.get_mut(PathKeyRef::new(mnt, norm, follow).key()).map(|e| (e.fresh(), e)) {
        Some((true, e)) if chrooted && e.abs => {
            others = true;
            false
        }
        Some((true, e)) => {
            PATHS_HIT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            e.used = true;
            // 覚えたのはほかの人かもしれない: だれでもは通れないディレクトリを、引く人が通れるか (たどるときと同じ順に)
            if !e.gates.is_empty() {
                let cred = crate::proc::current_cred_ref();
                for g in &e.gates {
                    if let Err(err) = cred.check(&Meta { mode: g.mode, uid: g.uid, gid: g.gid, ..Meta::default() }, crate::cred::X) {
                        // どのディレクトリかは覚えていないので、わけ (why.rs) のために 1 つずつたどりなおす (しくじる道だけ)
                        let mut t = Trace { ok: false, dirs: Vec::new(), gates: Vec::new(), prefixes: Vec::new(), abs: false };
                        let p = norm.clone();
                        return Err(walk(None, p, follow, &mut t).err().unwrap_or(err));
                    }
                }
            }
            return match &e.found {
                Some((walked, ino)) => Ok(f(walked, ino)),
                None => Err(crate::why::missing_cached(norm)),
            };
        }
        Some((false, _)) => true,
        None => false,
    };
    let key = PathKey::new(mnt, norm.clone(), follow);
    if stale {
        cache.remove(&key);
    }
    PATHS_MISS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let mut t = Trace { ok: !others, dirs: Vec::new(), gates: Vec::new(), prefixes: Vec::new(), abs: false };
    // 親のディレクトリを覚えていれば、そこから最後の名前だけを引く (Linux の dcache も名前ごと: 作ったばかりの
    // ファイルの stat で、ディレクトリまでを引きなおさない)。通ったディレクトリと通れるかは親の覚えから
    let mut start = None;
    let mut rest = key.path.clone();
    if let Some(cut) = key.path.rfind('/') {
        if let Some(e) = cache.get_mut(PathKeyRef::new(key.mnt, &key.path[..cut], true).key())
            && e.fresh()
            && !(chrooted && e.abs)
        {
            let cred = crate::proc::current_cred_ref();
            if let Some((walked, ino)) = &e.found {
                if e.gates.iter().all(|g| cred.check(&Meta { mode: g.mode, uid: g.uid, gid: g.gid, ..Meta::default() }, crate::cred::X).is_ok()) {
                    e.used = true;
                    start = Some((ino.clone(), walked.clone()));
                    rest = key.path[cut + 1..].to_string();
                    t.dirs = e.dirs.clone();
                    t.gates = e.gates.clone();
                    t.abs = e.abs;
                }
            }
        }
    }
    let r = walk(start, rest, follow, &mut t);
    // あったものと、ない (ENOENT) ものを覚える。たどっているあいだに変わったものがあれば (版がちがえば) 覚えない
    let keep = match &r {
        Ok(_) => true,
        Err(e) => *e == -ENOENT,
    };
    if keep && t.ok && t.dirs.iter().all(Pass::valid) && !PATHS_ALL.load(core::sync::atomic::Ordering::Relaxed) && !crate::heap::crowded() {
        let max = paths_max();
        if cache.len() >= max {
            // 古いものと、前にいっぱいになったときから引かれなかったものを捨てる (引かれたものは印を消して残す)。
            // あまり減らなければ全部
            PATHS_SWEEPS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            cache.retain(|_, e| core::mem::take(&mut e.used) && e.fresh());
            if cache.len() >= max / 4 * 3 {
                cache.clear();
            }
        }
        // 途中のディレクトリも (次にその中の名前を引くときは、そこから)
        for (walked, ino, d, g) in core::mem::take(&mut t.prefixes) {
            let (dirs, gates) = (t.dirs[..d].to_vec(), t.gates[..g].to_vec());
            cache.entry(PathKey::new(key.mnt, walked.clone(), true)).or_insert_with(|| PathEntry::new(Some((walked, ino)), dirs, gates));
        }
        let mut e = PathEntry::new(r.as_ref().ok().cloned(), t.dirs, t.gates);
        e.abs = t.abs;
        cache.insert(key, e);
    }
    r.map(|(w, i)| f(&w, &i))
}

/// パスの答えの覚え (dentry のキャッシュ): (マウントの namespace, 正規化したパス, 最後のリンクをたどるか) →
/// (たどったパスと inode か、ない (ENOENT)、通ったディレクトリ)。stat や open のたびに 1 つずつ名前を引いて
/// inode を作るのは高い (QEMU の TCG で、要素ごとに 20 us)。ないものも覚える (PATH やライブラリ、#include を
/// 探すときは、同じないものを何度も引く。ext4 は、ないものを引くたびにディレクトリのブロックをみな読む)。
/// 覚えるのは、たどったものがみな path_cacheable で、魔法のリンクがないときだけ。
/// 覚えはだれが引いても同じものを返すので、通ったディレクトリのうち u・g・o のどれかに x がないもの (/home/ai の
/// 0700 など) は属性も覚えておき、覚えから答えるたびに、引く人がそこを通れるかを確かめなおす (通れなければ、
/// たどったときと同じ EACCES)。覚えは通ったところ (ディレクトリと、そこで引いた名前) の版 (Pass、GENS) を持ち、
/// 名前が変わる (name_changed: 作る・消す・名前を変える) か、ディレクトリの属性が変わる (dir_changed: chmod、
/// chown) と版が進むので、そこを通ったものだけが古くなり、次に引いたときに捨てる (ないものも、その名前を探した
/// ところを持っているので、作れば古くなる。ほかの名前の覚えは残る: Linux の dcache と同じく名前ごと)。消した
/// ものの覚えは forget ですぐ捨てる (inode を持ったままにしない)。
/// マウントが変わったら names_changed で全部。いっぱいになったら (paths_max)、前にいっぱいになったときから
/// 引かれなかったものを捨てる。たどった途中のディレクトリも (ルートからリンクをたどらずに来たもの) 覚え、覚えに
/// ないパスは、親のディレクトリを覚えていればそこから最後の名前だけを引く (Linux の dcache が名前ごとに覚えるのと
/// 同じ: 作ったばかりのファイルの stat も、ディレクトリまでは引きなおさない)
struct PathEntry {
    /// たどったパスと inode。None はない (ENOENT)
    found: Option<(String, InodeRef)>,
    /// 前にいっぱいになったときから引かれたか
    used: bool,
    /// 通ったところ (ディレクトリと、そこで引いた名前の版)
    dirs: Vec<Pass>,
    /// 通ったディレクトリのうち、だれでもは通れないもの (通った順)
    gates: Vec<Gate>,
    /// 前にたしかめた (作った) ときの CHANGES
    checked: u64,
    /// / で始まるリンクを通った (答えがプロセスの根で変わる: 根が本当のルートの人の答え。chroot の中では使わない)
    abs: bool,
}

impl PathEntry {
    fn new(found: Option<(String, InodeRef)>, dirs: Vec<Pass>, gates: Vec<Gate>) -> PathEntry {
        if let Some((_, i)) = &found {
            *HOLDS.get().entry(i.id()).or_insert(0) += 1;
        }
        PathEntry { found, used: false, dirs, gates, checked: CHANGES.load(core::sync::atomic::Ordering::Acquire), abs: false }
    }

    /// 通ったところがどれも変わっていないか。前にたしかめてから版の表がまったく変わっていなければ、見なくてよい
    fn fresh(&mut self) -> bool {
        let now = CHANGES.load(core::sync::atomic::Ordering::Acquire);
        if self.checked == now {
            return true;
        }
        let ok = self.dirs.iter().all(Pass::valid);
        if ok {
            self.checked = now;
        }
        ok
    }
}

impl Drop for PathEntry {
    fn drop(&mut self) {
        if let Some((_, i)) = &self.found {
            let h = HOLDS.get();
            if let Some(n) = h.get_mut(&i.id()) {
                *n -= 1;
                if *n == 0 {
                    h.remove(&i.id());
                }
            }
        }
    }
}

/// inode (id) ごとの、それを持っている覚えの数 (ext4 は引くたびに別の InodeRef を作るので、Rc の数ではわからない)
static HOLDS: Bkl<alloc::collections::BTreeMap<(usize, u64), u32>> = Bkl::new(alloc::collections::BTreeMap::new());

/// だれでもは通れないディレクトリの、通れるかを決める属性 (Meta まるごとでは大きいので)
#[derive(Clone)]
struct Gate {
    mode: u32,
    uid: u32,
    gid: u32,
}

/// walk が集めるもの: 覚えてよいか、通ったディレクトリ、そのうちだれでもは通れないもの、それと途中のディレクトリ
/// (ルートからリンクをたどらずに来たもの: たどったパス、inode、そこまでの dirs と gates の数。lookup がそれも覚える)
struct Trace {
    ok: bool,
    dirs: Vec<Pass>,
    gates: Vec<Gate>,
    prefixes: Vec<(String, InodeRef, usize, usize)>,
    /// / で始まるリンクを通った (PathEntry の abs)
    abs: bool,
}

/// 覚えの鍵: (マウントの namespace, 正規化したパス, 最後のリンクをたどるか)。並びはパスのハッシュが先 (BTreeMap が引くたびに
/// 長いパス (前の部分が同じ) を何度もくらべないように。くらべるのは、ハッシュが同じもの 1 つだけ)
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct PathKey {
    hash: u64,
    mnt: u64,
    path: String,
    follow: bool,
}

impl PathKey {
    fn new(mnt: u64, path: String, follow: bool) -> PathKey {
        PathKey { hash: path_hash(mnt, &path, follow), mnt, path, follow }
    }
}

/// PathKey を、パスを写さずに引くための形 (BTreeMap の Borrow)。並びは PathKey の derive と同じ (hash, mnt, path, follow)
trait KeyParts {
    fn parts(&self) -> (u64, u64, &str, bool);
}

impl KeyParts for PathKey {
    fn parts(&self) -> (u64, u64, &str, bool) {
        (self.hash, self.mnt, &self.path, self.follow)
    }
}

struct PathKeyRef<'a>(u64, u64, &'a str, bool);

impl<'a> PathKeyRef<'a> {
    fn new(mnt: u64, path: &'a str, follow: bool) -> Self {
        PathKeyRef(path_hash(mnt, path, follow), mnt, path, follow)
    }

    fn key(&self) -> &(dyn KeyParts + 'a) {
        self
    }
}

impl KeyParts for PathKeyRef<'_> {
    fn parts(&self) -> (u64, u64, &str, bool) {
        (self.0, self.1, self.2, self.3)
    }
}

impl<'a> core::borrow::Borrow<dyn KeyParts + 'a> for PathKey {
    fn borrow(&self) -> &(dyn KeyParts + 'a) {
        self
    }
}

impl PartialEq for dyn KeyParts + '_ {
    fn eq(&self, o: &Self) -> bool {
        self.parts() == o.parts()
    }
}

impl Eq for dyn KeyParts + '_ {}

impl PartialOrd for dyn KeyParts + '_ {
    fn partial_cmp(&self, o: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for dyn KeyParts + '_ {
    fn cmp(&self, o: &Self) -> core::cmp::Ordering {
        self.parts().cmp(&o.parts())
    }
}

/// 覚えの鍵のハッシュ: 8 バイトずつ (FxHash と同じまぜかた)
fn path_hash(mnt: u64, path: &str, follow: bool) -> u64 {
    let b = path.as_bytes();
    let mut h = mnt.wrapping_mul(0x51_7cc1_b727_220a_95) ^ follow as u64;
    let mut i = 0;
    while i + 8 <= b.len() {
        let w = u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        h = (h.rotate_left(5) ^ w).wrapping_mul(0x51_7cc1_b727_220a_95);
        i += 8;
    }
    let mut last = [0u8; 8];
    last[..b.len() - i].copy_from_slice(&b[i..]);
    (h.rotate_left(5) ^ u64::from_le_bytes(last) ^ b.len() as u64).wrapping_mul(0x51_7cc1_b727_220a_95)
}

static PATHS: Bkl<alloc::collections::BTreeMap<PathKey, PathEntry>> = Bkl::new(alloc::collections::BTreeMap::new());
/// 版の表: (ディレクトリ, 名前の印) ごとに、その名前が変わる (作る・消す・名前を変える) たびに増やす数。印 ATTR は
/// ディレクトリの属性 (chmod、chown) の版。覚えは、通ったところの版を持っていて、引くときにちがえば古い (Linux の
/// dcache の d_seq のように、変わったときに覚えをみな見なおさない)。表は開番地法のハッシュ表 (キーはそのまま
/// くらべる)。半分まで埋まったら空にして EPOCH を進める (覚えはみな古くなる。ないものを探すのが長くならないように)。
/// 表と EPOCH は GENS のロックの中で読み書きする: 大きなロックなしの作る・消す (fastdir.rs) も版を進める
const GEN_SLOTS: usize = 16384;
const ATTR: u64 = u64::MAX;

#[derive(Clone, Copy)]
struct GenSlot {
    used: bool,
    dir: (usize, u64),
    name: u64,
    ver: u32,
}

/// 0 ばかりなので bss に置かれる
const EMPTY: GenSlot = GenSlot { used: false, dir: (0, 0), name: 0, ver: 0 };
struct Gens {
    slots: [GenSlot; GEN_SLOTS],
    /// 使っている slots の数
    used: usize,
    epoch: u32,
}
static GENS: crate::spinlock::SpinLock<Gens> = crate::spinlock::SpinLock::new(Gens { slots: [EMPTY; GEN_SLOTS], used: 0, epoch: 0 });
/// 版の表が変わった回数 (PathEntry::fresh。GENS のロックの中で増やす)
static CHANGES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// (dir, name) の場所: あればそこ、なければ入れるところ
fn gen_find(g: &[GenSlot; GEN_SLOTS], dir: (usize, u64), name: u64) -> usize {
    let mut i = (((dir.1 ^ (dir.0 as u64).rotate_left(32)) ^ name.rotate_left(17)).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 50) as usize;
    while g[i].used && (g[i].dir != dir || g[i].name != name) {
        i = (i + 1) % GEN_SLOTS;
    }
    i
}

fn gen_of(g: &[GenSlot; GEN_SLOTS], dir: (usize, u64), name: u64) -> u32 {
    g[gen_find(g, dir, name)].ver
}

fn gen_bump(dir: (usize, u64), name: u64) {
    let mut gs = GENS.lock();
    CHANGES.fetch_add(1, core::sync::atomic::Ordering::Release);
    let i = gen_find(&gs.slots, dir, name);
    if !gs.slots[i].used {
        if gs.used >= GEN_SLOTS / 2 {
            gs.slots.fill(EMPTY);
            gs.used = 0;
            gs.epoch = gs.epoch.wrapping_add(1);
            crate::statc::epoch_bump();
            return;
        }
        gs.used += 1;
        gs.slots[i] = GenSlot { used: true, dir, name, ver: 0 };
    }
    gs.slots[i].ver = gs.slots[i].ver.wrapping_add(1);
}

/// 名前の印 (FNV-1a)
// [lockless]
pub fn name_hash(name: &str) -> u64 {
    let h = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    if h == ATTR { 0 } else { h }
}

/// 覚えが通ったところ: ディレクトリ dir で名前 (の印 name) を引いたときの、名前の版とディレクトリの属性の版
#[derive(Clone, Copy)]
struct Pass {
    dir: (usize, u64),
    name: u64,
    ngen: u32,
    agen: u32,
    epoch: u32,
}

impl Pass {
    /// いまの版で (名前を引く前に作る: 引いているあいだに変わったものは、あとで古いとわかる)
    fn new(dir: (usize, u64), name: &str) -> Pass {
        let name = name_hash(name);
        let gs = GENS.lock();
        Pass { dir, name, ngen: gen_of(&gs.slots, dir, name), agen: gen_of(&gs.slots, dir, ATTR), epoch: gs.epoch }
    }

    fn valid(&self) -> bool {
        let gs = GENS.lock();
        self.epoch == gs.epoch && gen_of(&gs.slots, self.dir, self.name) == self.ngen && gen_of(&gs.slots, self.dir, ATTR) == self.agen
    }
}
/// 全部捨てる
static PATHS_ALL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// 覚えから答えた数 (/proc/bkl)
pub static PATHS_HIT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// 覚えになくてたどった数、いっぱいになって捨てた回数、変わったディレクトリを知らせた数 (/proc/ai/fs)
pub static PATHS_MISS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static PATHS_SWEEPS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static PATHS_INVAL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// 覚えるのは (ヒープの大きさ / 16 KiB) こまで: 1 つ 700 バイトほどなので、ヒープの 4% ほど
/// (32 MiB で 2048、64 MiB で 4096、16384 まで)
fn paths_max() -> usize {
    (crate::heap::size() / 16384).clamp(2048, 16384)
}

/// マウントやルートが変わった: パスの覚えを全部捨てる (次に引くときに)
pub fn names_changed() {
    PATHS_ALL.store(true, core::sync::atomic::Ordering::Relaxed);
    crate::statc::epoch_bump();
}

/// ディレクトリ dir の属性 (chmod、chown) が変わった: dir を通ったパスの覚えはみな古い (次に引くときに捨てる)。
/// ディレクトリのときだけ呼ぶ (ふつうのファイルの属性は、覚えが答える inode からいつも読む)。statc の表は名前ごとの版
/// しか持たないので、みな古くする (ディレクトリの chmod や chown はまれ)
pub fn dir_changed(dir: (usize, u64)) {
    PATHS_INVAL.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    DIR_GENS[gen_slot(dir)].fetch_add(1, core::sync::atomic::Ordering::Release);
    gen_bump(dir, ATTR);
    crate::statc::epoch_bump();
}

/// ディレクトリ dir の中の名前 name が変わった (作る・消す・名前を変える・リンク): dir で name を引いたパスの覚え
/// (その下のものも) だけが古い。ほかの名前の覚えは残る (Linux の dcache も名前ごと)
pub fn name_changed(dir: (usize, u64), name: &str) {
    PATHS_INVAL.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    DIR_GENS[gen_slot(dir)].fetch_add(1, core::sync::atomic::Ordering::Release);
    let h = name_hash(name);
    gen_bump(dir, h);
    crate::statc::name_bump(dir, h);
}

/// 消したもの、名前を変えたものの覚えをすぐ捨てる (パス full: リンクをたどったあとの、先頭 / なし)。古い覚えは
/// 次に引くまで残るので、消したファイルの inode を持ったままにしない (持っていると ext4 は片づけずに orphan として
/// 残す。Linux の d_delete)
pub fn forget(full: &str) {
    if let Some(id) = forget_path(full) {
        forget_gone(id);
    }
}

/// full の覚え (たどるもの、たどらないもの) を捨てる。答えていた inode の id を返す (forget_gone へ)。unlinkat は
/// 消す前に呼ぶ: 覚えが inode を持ったままだと、ext4 は消したファイルをまだ使われているものとして orphan のリストに
/// 入れ、覚えを捨てたときに片づける (inode とスーパーブロックを 2 度ずつ書く)。Linux の d_delete も、dentry を
/// 使っているのが自分だけなら、その場で inode を手放す。消せなかったときは、次に引いたときに覚えなおす
pub fn forget_path(full: &str) -> Option<(usize, u64)> {
    let cache = PATHS.get();
    let mnt = current_mnt().id;
    let mut held = None;
    for follow in [true, false] {
        if let Some(e) = cache.remove(PathKeyRef::new(mnt, full, follow).key()) {
            held = held.or(e.found.as_ref().map(|(_, i)| i.id()));
        }
    }
    held
}

/// ほかの書きかた (リンクやバインドマウントを通ったパス) の覚えも、消えたもの (リンクが 0) を持っていれば捨てる。
/// まだ持っている覚えがあるときだけ全部を見る (rm -r のように 1 つずつ消すときは、ふつう見ない)
pub fn forget_gone(id: (usize, u64)) {
    if !HOLDS.get().contains_key(&id) {
        return;
    }
    // リンクの数は表をなめる外で見る (inode を読むと、ディスクを待って眠るかもしれない)
    let holder = PATHS.get().values().find_map(|e| e.found.as_ref().filter(|(_, x)| x.id() == id).map(|(_, x)| x.clone()));
    if holder.is_none_or(|x| x.meta().nlink != 0) {
        return;
    }
    forget_ino(id);
}

/// inode id を答える覚えを、どの書きかたのものでもみな捨てる。ファイルシステムがリンクを 0 にするところから
/// (ext4 の unlink_node、tmpfs の unlink): 名前を変えたディレクトリの下の古いパスや、入れかえる前の名前の覚えは forget_path が
/// 引かないので、inode を持ったままだと ext4 は消したファイルを orphan として残す (Linux の d_delete は、消した
/// dentry を負にして inode を手放す)。持っている覚えがなければ表をなめない
pub fn forget_ino(id: (usize, u64)) {
    if !HOLDS.get().contains_key(&id) {
        return;
    }
    PATHS.get().retain(|_, e| !e.found.as_ref().is_some_and(|(_, x)| x.id() == id));
}

/// 作ったばかりのもの (親 parent の中の name、パス full: リンクをたどったあとの、先頭 / なし) を覚える (Linux の
/// d_instantiate: 作ったあとの stat や open は、引かずに答える)。親を覚えているときだけ (通ったディレクトリと
/// 通れるかは親の覚えから)。リンクは作らないもの (ふつうのファイルとディレクトリ) だけ。follow ありの答え (stat、open)
pub fn remember_new(full: &str, parent: &InodeRef, name: &str, ino: &InodeRef) {
    if !ino.path_cacheable() || crate::heap::crowded() || PATHS_ALL.load(core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let cache = PATHS.get();
    let Some(cut) = full.rfind('/') else { return };
    let mnt = current_mnt().id;
    let full_len = cache.len();
    let Some(pe) = cache.get_mut(PathKeyRef::new(mnt, &full[..cut], true).key()) else { return };
    if !pe.found.as_ref().is_some_and(|(_, p)| p.id() == parent.id()) || !pe.fresh() || full_len >= paths_max() {
        return;
    }
    let m = parent.meta();
    let mut dirs = pe.dirs.clone();
    // 作ったあとの版で (作ったときに name_changed が増やしている)
    dirs.push(Pass::new(parent.id(), name));
    let mut gates = pe.gates.clone();
    if m.mode & 0o111 != 0o111 {
        gates.push(Gate { mode: m.mode, uid: m.uid, gid: m.gid });
    }
    cache.insert(PathKey::new(mnt, full.to_string(), true), PathEntry::new(Some((full.to_string(), ino.clone())), dirs, gates));
}

/// ディレクトリの中が変わった数。id で 256 の箱に分けて数える (同じ箱のほかのディレクトリで増えることもある)。
/// 開いたディレクトリの一覧を読みなおすかどうか (file.rs の getdents)
static DIR_GENS: [core::sync::atomic::AtomicU64; 256] = [const { core::sync::atomic::AtomicU64::new(0) }; 256];

fn gen_slot(dir: (usize, u64)) -> usize {
    ((dir.1 ^ (dir.0 as u64).rotate_left(32)).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize
}

pub fn dir_gen(dir: (usize, u64)) -> u64 {
    DIR_GENS[gen_slot(dir)].load(core::sync::atomic::Ordering::Acquire)
}

/// 大きなロックなしの stat (statc.rs) が覚えるもの: パスの覚えに norm (先頭 / なし、畳んだもの) があって、いまも正しく、
/// 答えが ino (None なら「ない」) なら、通ったところ ((ディレクトリ, 名前) の statc の箱と、その版) と、だれでもは通れないディレクトリの
/// (mode, uid, gid) と、リンクをたどらずに着いたか (たどったパスが norm のまま) と、着いたところのマウント (mount_word)。statc の版は、覚えがいまも正しいかを確かめる
/// 前に読む: 大きなロックなしの作る・消す (fastdir.rs) は、書きかえてから vfs の版を進め、それから statc の版を進めるので、
/// 確かめたあとに変わったものは、読んだ版が古い
#[allow(clippy::type_complexity)]
pub fn fast_stat_trail(norm: &str, follow: bool, ino: Option<&InodeRef>) -> Option<(Vec<(usize, u64)>, Vec<(u32, u32, u32)>, bool, u64)> {
    if PATHS_ALL.load(core::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let cache = PATHS.get();
    let e = cache.get_mut(PathKeyRef::new(current_mnt().id, norm, follow).key())?;
    let same = match (&e.found, ino) {
        (Some((_, i)), Some(ino)) => i.id() == ino.id(),
        (None, None) => true,
        _ => false,
    };
    if !same {
        return None;
    }
    let dirs = e.dirs.iter().map(|p| crate::statc::name_box(p.dir, p.name)).map(|b| (b, crate::statc::box_ver(b))).collect();
    if !e.fresh() {
        return None;
    }
    let (plain, mnt) = e.found.as_ref().map_or((false, 0), |(walked, _)| (walked == norm, mount_word(walked)));
    Some((dirs, e.gates.iter().map(|g| (g.mode, g.uid, g.gid)).collect(), plain, mnt))
}

/// いま覚えている数と、そのうちないもの (/proc/bkl)
pub fn paths_len() -> (usize, usize) {
    let cache = &*PATHS.get();
    (cache.len(), cache.values().filter(|e| e.found.is_none()).count())
}

/// /proc/ai/fs の paths: 数、ないもの、上限、当たり、外れ、捨てた回数、変わったディレクトリの数
pub fn paths_json() -> String {
    use core::sync::atomic::Ordering::Relaxed;
    let (n, neg) = paths_len();
    alloc::format!(
        "{{\"entries\":{},\"negative\":{},\"max\":{},\"hits\":{},\"misses\":{},\"sweeps\":{},\"invalidations\":{}}}",
        n,
        neg,
        paths_max(),
        PATHS_HIT.load(Relaxed),
        PATHS_MISS.load(Relaxed),
        PATHS_SWEEPS.load(Relaxed),
        PATHS_INVAL.load(Relaxed)
    )
}

/// id の inode の名前 (パスの覚えにあれば。/proc/ai/mem のページキャッシュのファイルの名前)
pub fn path_of_id(id: (usize, u64)) -> Option<String> {
    let cache = &*PATHS.get();
    cache.values().filter_map(|e| e.found.as_ref()).find(|(_, i)| i.id() == id).map(|(w, _)| alloc::format!("/{}", w))
}

/// /proc/ai/fs の mounts: はじめの namespace のマウント (ルートも) と、それぞれのファイルシステムの中の様子 (fs_stats)
pub fn mounts_json() -> String {
    let esc = crate::debug::esc;
    let stats = |i: Option<&InodeRef>| i.and_then(|i| i.fs_stats()).unwrap_or_else(|| String::from("null"));
    let (src, ty) = ROOT_INFO.get().clone();
    let root = ROOT.get().clone();
    let mut v = alloc::vec![alloc::format!("{{\"target\":\"/\",\"source\":\"{}\",\"type\":\"{}\",\"ro\":false,\"stats\":{}}}", esc(&src), esc(&ty), stats(root.as_ref()))];
    for m in init_mnt().list.borrow().iter() {
        v.push(alloc::format!(
            "{{\"target\":\"/{}\",\"source\":\"{}\",\"type\":\"{}\",\"ro\":{},\"stats\":{}}}",
            esc(&m.target),
            esc(&m.source),
            esc(&m.fstype),
            m.ro,
            stats(Some(&m.root))
        ));
    }
    alloc::format!("[{}]", v.join(","))
}

/// 開いているディレクトリ dir (パスは dir_path) から、相対の path を (openat などの dirfd)。
/// .. があるときは、パスの文字の上で畳むので、ふつうの lookup で
pub fn lookup_at(dir: &InodeRef, dir_path: &str, path: &str, follow: bool) -> Result<(String, InodeRef), i64> {
    if let Some(r) = cached_at(dir, dir_path, path, follow) {
        return r;
    }
    if !path.is_empty() && (!simple(path) || dir_path.starts_with('\0')) {
        return found(lookup_resolve((dir.clone(), dir_path.trim_matches('/').to_string()), path, follow, 0, false)?);
    }
    if path.is_empty() || path.starts_with('/') || path.split('/').any(|c| c == "..") {
        return lookup(dir_path, path, follow);
    }
    let rel = path.split('/').filter(|c| !c.is_empty() && *c != ".").collect::<Vec<_>>().join("/");
    walk(Some((dir.clone(), dir_path.trim_matches('/').to_string())), rel, follow, &mut Trace { ok: false, dirs: Vec::new(), gates: Vec::new(), prefixes: Vec::new(), abs: false })
}

/// /proc/sys/fs の protected_symlinks、protected_hardlinks、protected_fifos、protected_regular (Linux の fs/namei.c)。Linux の
/// カーネルのはじめの値は 0 で、systemd の 50-default.conf が 1 にする。aios は、設定がなくても守られるように、はじめから 1
pub static PROTECTED_SYMLINKS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(1);
pub static PROTECTED_HARDLINKS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(1);
pub static PROTECTED_FIFOS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(1);
pub static PROTECTED_REGULAR: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(1);

/// みなの置き場 (/tmp のように、だれでも書けて sticky なもの) か
fn shared(dir: &Meta) -> bool {
    dir.mode & (crate::cred::S_ISVTX | 0o002) == crate::cred::S_ISVTX | 0o002
}

/// パスの最後の名前のリンク link をたどってよいか (Linux の may_follow_link): みなの置き場 dir にあるリンクは、自分のものか、
/// dir の持ち主のもの (root の書くはずの名前に先にリンクを置いて、ほかのファイルに書かせることができないように)
pub fn may_follow_link(dir: &Meta, link: &Meta) -> Result<(), i64> {
    if PROTECTED_SYMLINKS.load(core::sync::atomic::Ordering::Relaxed) == 0 || !shared(dir) || link.uid == dir.uid || link.uid == crate::cred::current().fsuid {
        return Ok(());
    }
    Err(-crate::cred::EACCES)
}

/// O_CREAT の open が、もうある ino を開いてよいか (Linux の may_create_in_sticky): sticky なディレクトリ dir の、ほかの人が先に
/// 作った FIFO とふつうのファイルは、作ったつもりで開かない
pub fn may_create_in_sticky(dir: &Meta, ino: &Meta) -> Result<(), i64> {
    let level = match ino.mode & S_IFMT {
        S_IFREG => &PROTECTED_REGULAR,
        S_IFIFO => &PROTECTED_FIFOS,
        _ => return Ok(()),
    }
    .load(core::sync::atomic::Ordering::Relaxed);
    if level == 0 || dir.mode & crate::cred::S_ISVTX == 0 || ino.uid == dir.uid || ino.uid == crate::cred::current().fsuid {
        return Ok(());
    }
    if dir.mode & 0o002 != 0 || dir.mode & 0o020 != 0 && level >= 2 {
        return Err(-crate::cred::EACCES);
    }
    Ok(())
}

/// 文字の上で畳んでも Linux と同じ答えになるパス: 名前のあとの .. がなく (先頭の .. は基準のディレクトリを戻る
/// だけ: 基準はたどったあとのパスなので、文字の上で戻ってよい)、最後が / や /. でない (name/ と name/. は、
/// name がディレクトリでなければならず、リンクならたどる)。ほかは lookup_resolve で 1 つずつ
fn simple(path: &str) -> bool {
    let mut named = false;
    for c in path.split('/') {
        match c {
            "" | "." => {}
            ".." if named => return false,
            ".." => {}
            _ => named = true,
        }
    }
    // "." だけも: そのディレクトリを通れること (Linux はどの名前の前にも may_lookup をする。. でも)
    path != "." && !(path.len() > 1 && (path.ends_with('/') || path.ends_with("/.")))
}

/// lookup_resolve の答えを lookup の形に (最後の名前がなければ ENOENT)
fn found(r: Resolved) -> Result<(String, InodeRef), i64> {
    match r {
        Resolved::Found(p, i) => Ok((p, i)),
        Resolved::Missing(_, w, c) => Err(crate::why::at(-ENOENT, &w, &c)),
    }
}

/// path (start があればそこからの相対、なければルートから) をたどる
/// t: 答えを覚えてよいか (だめなら ok を false に) と、通ったディレクトリ (lookup の PATHS)、そのうちだれでもは通れないもの
/// ディスクは、たどるのをやめて何も持たずに待つ (proc::io_restart)
fn walk(start: Option<(InodeRef, String)>, path: String, follow: bool, t: &mut Trace) -> Result<(String, InodeRef), i64> {
    // 覚え (PATHS) になかったもの。vfs:lookup との回数の差が、覚えから答えた数
    let _p = crate::debug::span("vfs:walk");
    let (ok, abs) = (t.ok, t.abs);
    let had = (t.dirs.len(), t.gates.len(), t.prefixes.len());
    crate::proc::io_restart(|| {
        (t.ok, t.abs) = (ok, abs);
        t.dirs.truncate(had.0);
        t.gates.truncate(had.1);
        t.prefixes.truncate(had.2);
        walk_once(start.clone(), path.clone(), follow, t)
    })
}

fn walk_once(mut start: Option<(InodeRef, String)>, mut path: String, follow: bool, t: &mut Trace) -> Result<(String, InodeRef), i64> {
    let cred = crate::cred::current();
    // ルートからリンクをたどらずに来たあいだだけ、途中のディレクトリを t.prefixes に (覚えてよいもの)
    let mut direct = start.is_none();
    // リンクは 40 こまで (Linux の MAXSYMLINKS)
    'restart: for _ in 0..=40 {
        let comps: Vec<String> = path.split('/').filter(|c| !c.is_empty()).map(String::from).collect();
        let (mut cur, mut walked) = start.take().unwrap_or_else(|| (cross(root()), String::new()));
        // いまのディレクトリの属性 (次の要素の分は、たどったときに読んだものを使う)
        let mut m = cur.meta();
        t.ok &= cur.path_cacheable();
        for (i, c) in comps.iter().enumerate() {
            if !m.is_dir() {
                return Err(crate::why::at(-ENOTDIR, &walked, ""));
            }
            // ディレクトリを通るには x が要る
            may(&cur, &m, cred, crate::cred::X).map_err(|e| crate::why::at(e, &walked, ""))?;
            if m.mode & 0o111 != 0o111 {
                t.gates.push(Gate { mode: m.mode, uid: m.uid, gid: m.gid });
            }
            t.dirs.push(Pass::new(cur.id(), c));
            // 長すぎる名前は、引くところで (Linux のファイルシステムの lookup と同じ)
            if c.len() > 255 {
                return Err(crate::why::at(-ENAMETOOLONG, &walked, c));
            }
            let next = cross(cur.lookup(c).map_err(|e| crate::why::at(e, &walked, c))?);
            t.ok &= next.path_cacheable();
            let last = i + 1 == comps.len();
            let nm = next.meta();
            if nm.mode & S_IFMT == S_IFLNK && (!last || follow) {
                // リンクの中身が変わるのは消して作りなおすとき (names_changed) なので、たどった答えも覚えてよい。
                // 魔法のリンク (/proc/self/fd/N) と、たどってよいかが人でかわるもの (may_follow_link) は覚えない
                next.may_follow()?;
                if last && shared(&m) {
                    t.ok = false;
                    may_follow_link(&m, &nm).map_err(|e| crate::why::at(e, &walked, c))?;
                }
                if let Some((p, ino)) = next.magic_link() {
                    t.ok = false;
                    if last {
                        return Ok((p.trim_start_matches('/').to_string(), ino));
                    }
                    // /proc/self/fd/N/... : 開いているディレクトリから先をたどる
                    if !ino.meta().is_dir() {
                        return Err(-ENOTDIR);
                    }
                    // ほかの namespace のもの (/proc/PID/root/...) とはなれたマウントは、その表で
                    if p.starts_with('\0') {
                        return found(lookup_resolve((ino, p), &comps[i + 1..].join("/"), follow, 0, false)?);
                    }
                    walked = p.trim_start_matches('/').to_string();
                    m = ino.meta();
                    cur = ino;
                    continue;
                }
                let target = next.readlink()?;
                if target.is_empty() {
                    return Err(crate::why::at(-ENOENT, &walked, c));
                }
                // 途中に .. のあるリンクや、/ で終わるリンク: 文字の上で畳まず、いまのディレクトリから 1 つずつ (覚えない)。
                // .. で始まるもの (../lib/x) は、walked にもうリンクがないので、文字の上で上がってよい: 根で変わるとき
                // (chroot の中) と、walked がルートからたどれるとはかぎらないとき (魔法のリンクのあと) のほかは
                let mut rest = target.clone();
                for c in &comps[i + 1..] {
                    rest.push('/');
                    rest.push_str(c);
                }
                let up = !target.starts_with('/') && target.split('/').find(|c| !c.is_empty() && *c != ".") == Some("..");
                if !simple(&rest) || up && (!t.ok || crate::proc::chrooted()) {
                    t.ok = false;
                    return found(lookup_resolve((cur.clone(), walked.clone()), &rest, follow, 0, false)?);
                }
                // 相対で .. のないリンク (bin/true -> coreutils など) は、いまのディレクトリから続ける
                // (ルートからたどりなおさない)。絶対のリンクはルートから
                let mut np = if up {
                    t.abs = true;
                    normalize(&walked, &target)
                } else if !target.starts_with('/') {
                    start = Some((cur.clone(), walked.clone()));
                    target.split('/').filter(|c| !c.is_empty() && *c != ".").collect::<Vec<_>>().join("/")
                } else {
                    // プロセスの根から: 答えは根で変わる (chroot の中では覚えない。failfs の根なら通れない)
                    if crate::proc::failfs_root() {
                        return Err(-EOPNOTSUPP);
                    }
                    t.abs = true;
                    if crate::proc::chrooted() {
                        t.ok = false;
                    }
                    normalize(&walked, &target)
                };
                for rest in &comps[i + 1..] {
                    np.push('/');
                    np.push_str(rest);
                }
                path = np;
                direct = false;
                continue 'restart;
            }
            if !walked.is_empty() {
                walked.push('/');
            }
            walked.push_str(c);
            if direct && t.ok && !last && nm.is_dir() {
                t.prefixes.push((walked.clone(), next.clone(), t.dirs.len(), t.gates.len()));
            }
            cur = next;
            m = nm;
        }
        return Ok((walked, cur));
    }
    Err(crate::why::at(-ELOOP, &path, ""))
}

pub fn resolve(cwd: &str, path: &str, follow: bool) -> Result<InodeRef, i64> {
    if path.is_empty() {
        return Ok(cross(root()));
    }
    lookup_by(cwd, path, follow, |_, i| i.clone())
}

/// lookup_at をパスの覚えから: 開いているディレクトリのパス (dir_path) の覚えが、いまもそのディレクトリ (dir) なら
/// (名前を変えられていなければ)、dir_path/path の覚えで答える。通れるかは dir から先のディレクトリだけ (Linux も、
/// 開いているディレクトリの上は見ない: 上が通れなくなっても引ける)。覚えになければ、上も通れる人なら、ふつうの
/// lookup で引いて覚える (同じ答えになる)。どれでもなければ None (dir から 1 つずつたどる)
fn cached_at(dir: &InodeRef, dir_path: &str, path: &str, follow: bool) -> Option<Result<(String, InodeRef), i64>> {
    cached_at_by(dir, dir_path, path, follow, true, |w, i| (w.to_string(), i.clone()))
}

/// cached_at と同じだが、覚えになければたどらずに None (開いたファイルを借りたまま引く: sysfile の at_path)。
/// 答えはパスを写さずに inode だけ
pub fn cached_ino_at(dir: &InodeRef, dir_path: &str, path: &str, follow: bool) -> Option<Result<InodeRef, i64>> {
    cached_at_by(dir, dir_path, path, follow, false, |_, i| i.clone())
}

/// 覚えを引くだけのときに、畳んだパスを作る入れもの (大きなロックの中で使い、毎回 String を作らない)
static NORM: Bkl<String> = Bkl::new(String::new());

/// cached_at の中身。見つかったものは f(たどったパス, inode) に。walk なら、覚えになくて dir の上を通れるとき
/// dir のパスからたどる (lookup_by)。引くだけのときは、パスの入れものも鍵も作らない (NORM と PathKeyRef)
fn cached_at_by<T>(dir: &InodeRef, dir_path: &str, path: &str, follow: bool, walk: bool, f: impl Fn(&str, &InodeRef) -> T) -> Option<Result<T, i64>> {
    if path.is_empty() || path.starts_with('/') || dir_path.starts_with('\0') || !dir.path_cacheable() || PATHS_ALL.load(core::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let base = dir_path.trim_matches('/');
    let norm = NORM.get();
    if !normal_into(norm, base, path, true) {
        return None;
    }
    // .. で dir の外に出るものはしない (dir の上を見ない、とは言えない)
    if !norm.starts_with(base) || (!base.is_empty() && norm.len() > base.len() && norm.as_bytes()[base.len()] != b'/') {
        return None;
    }
    let mnt = current_mnt().id;
    let cache = PATHS.get();
    let e0 = cache.get_mut(PathKeyRef::new(mnt, base, true).key())?;
    if !e0.fresh() || !e0.found.as_ref().is_some_and(|(_, i)| i.id() == dir.id()) {
        return None;
    }
    let g0 = e0.gates.len();
    let cred = crate::proc::current_cred_ref();
    let gate_ok = |g: &Gate| cred.check(&Meta { mode: g.mode, uid: g.uid, gid: g.gid, ..Meta::default() }, crate::cred::X);
    if let Some(e) = cache.get_mut(PathKeyRef::new(mnt, norm, follow).key())
        && e.fresh()
        && e.gates.len() >= g0
        && !(e.abs && crate::proc::chrooted())
    {
        PATHS_HIT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        e.used = true;
        for g in &e.gates[g0..] {
            if let Err(err) = gate_ok(g) {
                return Some(Err(err));
            }
        }
        return Some(match &e.found {
            Some((walked, ino)) => Ok(f(walked, ino)),
            None => Err(-ENOENT),
        });
    }
    // 覚えになかった: dir の上 (dir の覚えのゲート) をこの人が通れるなら、dir のパスからたどる
    if !walk {
        return None;
    }
    let above = cache.get(PathKeyRef::new(mnt, base, true).key()).is_some_and(|e0| e0.gates.iter().all(|g| gate_ok(g).is_ok()));
    if above { Some(lookup_by(base, path, follow, f)) } else { None }
}

/// 最後の要素の親ディレクトリと名前
pub fn parent_of(cwd: &str, path: &str) -> Result<(InodeRef, String), i64> {
    parent_path(cwd, path).map(|(parent, name, _)| (parent, name))
}

/// 最後の要素の親ディレクトリと名前、それに作るもののパス (リンクをたどったあとの、先頭 / なし)。
/// 最後が . や .. や / なら EEXIST (作るものの答え。消す・名前を変えるものは parent_last でそれぞれに)
pub fn parent_path(cwd: &str, path: &str) -> Result<(InodeRef, String, String), i64> {
    let p = parent_last(None, cwd, path)?;
    if p.last != Last::Norm {
        return Err(-EEXIST);
    }
    p.alive()?;
    p.name_ok()?;
    Ok((p.dir, p.name, p.full))
}

/// 最後の名前の種類 (Linux の LAST_NORM、LAST_DOT、LAST_DOTDOT、LAST_ROOT)
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Last {
    Norm,
    Dot,
    DotDot,
    Root,
}

/// 作る・消す・名前を変えるところ (Linux の filename_parentat): 最後の名前の親と、その名前と種類、名前のあとに /
/// があったか、作るもののパス (先頭 / なし)。最後の名前を引くのも、. と .. と / をどうするかもシステムコールごとに
pub struct Parent {
    pub dir: InodeRef,
    pub name: String,
    pub last: Last,
    pub slash: bool,
    pub full: String,
    /// 親が消したディレクトリ (開いたまま rmdir されたもの) で、名前を引けば ENOENT (Linux の IS_DEADDIR)。
    /// 名前を引くところで alive を見る (rename は . .. / の EBUSY と EXDEV をそれより先に見る)
    pub dead: bool,
}

impl Parent {
    /// 親が消したディレクトリなら ENOENT (Linux の __lookup_slow: ファイルシステムの lookup より先)
    pub fn alive(&self) -> Result<(), i64> {
        if self.dead { Err(-ENOENT) } else { Ok(()) }
    }

    /// 最後の名前を引けるか (Linux のファイルシステムの lookup と同じく、長すぎれば引くところで ENAMETOOLONG)
    pub fn name_ok(&self) -> Result<(), i64> {
        if self.name.len() > 255 { Err(-ENAMETOOLONG) } else { Ok(()) }
    }
}

/// path の Parent。start (dirfd のディレクトリ (inode, パス)) か、なければ cwd から。親までは lookup と同じく
/// (.. は 1 つずつ: その前の名前もあってディレクトリでなければならない)、親は通れる (x) こと (Linux の
/// link_path_walk は、最後の名前の前にも may_lookup をする)
pub fn parent_last(start: Option<(InodeRef, String)>, cwd: &str, path: &str) -> Result<Parent, i64> {
    if path.is_empty() {
        return Err(-ENOENT);
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        // / そのもの
        let (w, r, _) = proc_root()?;
        return Ok(Parent { dir: r, name: String::new(), last: Last::Root, slash: false, full: w, dead: false });
    }
    let slash = trimmed.len() < path.len();
    let (dpart, name) = match trimmed.rsplit_once('/') {
        Some(("", n)) => ("/", n),
        Some((d, n)) => (d, n),
        None => ("", trimmed),
    };
    let last = match name {
        "." => Last::Dot,
        ".." => Last::DotDot,
        _ => Last::Norm,
    };
    let (dw, dir) = match (dpart.is_empty(), start) {
        (true, Some((i, p))) => (p.trim_matches('/').to_string(), i),
        (true, None) => (cwd.trim_matches('/').to_string(), cwd_inode(cwd)?),
        (false, Some((i, p))) => lookup_at(&i, &p, dpart, true)?,
        (false, None) => lookup(cwd, dpart, true)?,
    };
    let m = dir.meta();
    if !m.is_dir() {
        return Err(-ENOTDIR);
    }
    crate::cred::current().check(&m, crate::cred::X)?;
    // 消したディレクトリ (開いたまま rmdir されたもの) の中の名前は、引くところで ENOENT (Linux の IS_DEADDIR。alive)
    let dead = last == Last::Norm && m.nlink == 0;
    let full = if dw.is_empty() { name.to_string() } else { alloc::format!("{}/{}", dw, name) };
    Ok(Parent { dir, name: name.to_string(), last, slash, full, dead })
}

// ---- openat2 の resolve (RESOLVE_*) ----

pub const RESOLVE_NO_XDEV: u64 = 0x01;
pub const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
pub const RESOLVE_NO_SYMLINKS: u64 = 0x04;
pub const RESOLVE_BENEATH: u64 = 0x08;
pub const RESOLVE_IN_ROOT: u64 = 0x10;
pub const RESOLVE_CACHED: u64 = 0x20;
pub const RESOLVE_ALL: u64 = 0x3f;

/// lookup_resolve の答え: あったもの (パス, inode) か、最後の名前だけがないもの (作るところ: 親, そのパス, 名前)
pub enum Resolved {
    Found(String, InodeRef),
    Missing(InodeRef, String, String),
}

/// たどっているところ: (パス (先頭 / なし), inode, マウントをまたいで入ったか (マウントの根))
type Step = (String, InodeRef, bool);

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { alloc::format!("{}/{}", dir, name) }
}

/// プロセスのルート (chroot。なければ名前空間のルート)。failfs の根は通れない (EOPNOTSUPP)
fn proc_root() -> Result<Step, i64> {
    let r = crate::proc::current_root();
    if r.is_empty() {
        return Ok((String::new(), cross(root()), false));
    }
    if r == FAILFS {
        return Err(-EOPNOTSUPP);
    }
    if r.starts_with('\0') && let Some(i) = crate::proc::current().files().root_ino.clone() {
        return Ok((r, i, false));
    }
    let (p, i) = lookup("", &r, true)?;
    Ok((p, i, false))
}

/// ディレクトリのパス (たどったあとのもの) と、その上のディレクトリをみな。いちばん上はプロセスのルート (パスが
/// ルートの外なら (chroot の前に開いたもの)、名前空間のルート。normalize と同じく、そこからは .. で上に出る)
fn chain(path: &str) -> Result<Vec<Step>, i64> {
    // failfs の根なら、どのパスも根の外
    let r = if crate::proc::failfs_root() { None } else { Some(proc_root()?) };
    // 印のあるパスは、印のところ (その namespace の根か、はなれたマウントの根) から
    let (h, rest) = home::head(path);
    let (rest, mut out) = match r {
        Some(r) if r.0 == h || path == r.0 || path.starts_with(&alloc::format!("{}/", r.0)) => (&path[r.0.len()..], alloc::vec![r]),
        _ => (rest, alloc::vec![(h.to_string(), head_dir(h)?, false)]),
    };
    for c in rest.split('/').filter(|c| !c.is_empty()) {
        let (w, cur) = out.last().map(|s| (s.0.clone(), s.1.clone())).unwrap();
        let raw = cur.lookup(c)?;
        let next = cross_by(&w, raw.clone());
        let crossed = next.id() != raw.id();
        out.push((join(&w, c), next, crossed));
    }
    Ok(out)
}

/// openat2 の resolve のきまりで、start (dirfd のディレクトリ (inode, パス)) から path をたどる。lookup とちがい、.. と
/// リンクは 1 つずつ (lookup のようにパスの文字の上で先に畳まない) なので、どこから外に出ようとしたかがわかる:
///   BENEATH: start の外に出るもの (start の .. 、絶対パス、絶対のリンク、魔法のリンク) は EXDEV
///   IN_ROOT: start をルートに (絶対パスと絶対のリンクは start から、start の .. は start)。魔法のリンクは EXDEV
///   NO_SYMLINKS: リンクは ELOOP (魔法のリンクも)。NO_MAGICLINKS: 魔法のリンク (/proc/self/fd/N) は ELOOP
///   NO_XDEV: マウントをまたぐもの (入るのも、.. で出るのも、ほかのマウントへのリンクも) は EXDEV
/// 最後の名前だけがなければ Missing (O_CREAT が作るところ)。答えは覚えない (lookup の PATHS は使わない)
pub fn lookup_resolve(start: (InodeRef, String), path: &str, follow: bool, resolve: u64, creat: bool) -> Result<Resolved, i64> {
    lookup_resolve_excl(start, path, follow, resolve, creat, false)
}

/// lookup_resolve の、O_CREAT と O_EXCL の open (excl): 最後の名前は覚えていても聞きなおす (Inode::lookup_fresh)
pub fn lookup_resolve_excl(start: (InodeRef, String), path: &str, follow: bool, resolve: u64, creat: bool, excl: bool) -> Result<Resolved, i64> {
    let _p = crate::debug::span("vfs:resolve");
    crate::proc::io_restart(|| resolve_once(start.clone(), path, follow, resolve, creat, excl))
}

fn resolve_once(start: (InodeRef, String), path: &str, follow: bool, resolve: u64, creat: bool, excl: bool) -> Result<Resolved, i64> {
    let beneath = resolve & RESOLVE_BENEATH != 0;
    let in_root = resolve & RESOLVE_IN_ROOT != 0;
    let no_xdev = resolve & RESOLVE_NO_XDEV != 0;
    let no_symlinks = resolve & RESOLVE_NO_SYMLINKS != 0;
    let no_magic = no_symlinks || resolve & RESOLVE_NO_MAGICLINKS != 0;
    let cred = crate::cred::current();
    let start: Step = (start.1.trim_matches('/').to_string(), start.0, false);
    // name/ はディレクトリでなければならない (リンクならたどる)。最後のリンクの中身が / で終わるときも
    let mut must_dir = path.ends_with('/');
    let mut follow = follow || must_dir;
    // stack[0] がいちばん下: BENEATH と IN_ROOT なら start (その下には出ない)。ほかは、はじめは start で、.. で上に
    // 行くときにルートからの並び (chain) にかえる (at_root: いちばん下がもうルート)
    let mut at_root = false;
    let mut stack: Vec<Step> = if path.starts_with('/') {
        if beneath {
            return Err(-EXDEV);
        }
        if in_root {
            alloc::vec![start]
        } else {
            at_root = true;
            alloc::vec![proc_root()?]
        }
    } else {
        alloc::vec![start]
    };
    let mut todo: alloc::collections::VecDeque<String> = path.split('/').filter(|c| !c.is_empty()).map(String::from).collect();
    let mut links = 0;
    while let Some(c) = todo.pop_front() {
        let (w, cur) = stack.last().map(|s| (s.0.clone(), s.1.clone())).unwrap();
        let m = cur.meta();
        if !m.is_dir() {
            return Err(crate::why::at(-ENOTDIR, &w, ""));
        }
        // ディレクトリを通るには x が要る (. と .. も。Linux と同じ)
        may(&cur, &m, cred, crate::cred::X).map_err(|e| crate::why::at(e, &w, ""))?;
        if c == "." {
            continue;
        }
        if c == ".." {
            if stack.len() == 1 {
                if beneath {
                    return Err(-EXDEV);
                }
                if in_root || at_root {
                    continue;
                }
                at_root = true;
                // 消したディレクトリの上
                if stack[0].1.meta().nlink == 0 && !stack[0].0.is_empty() {
                    stack = chain(stack[0].0.rsplit_once('/').map_or("", |p| p.0))?;
                    continue;
                }
                // もうない namespace のマウントの根の上は、そこ (Linux の follow_dotdot: 親のマウントがない)
                if matches!(World::of(&stack[0].0).0, World::Gone(_)) && mount_of(&stack[0].0).1 {
                    continue;
                }
                stack = chain(&stack[0].0)?;
                if stack.len() == 1 {
                    continue;
                }
            }
            let (_, _, crossed) = stack.pop().unwrap();
            if crossed && no_xdev {
                return Err(-EXDEV);
            }
            continue;
        }
        let last = todo.is_empty();
        // O_CREAT で、たどったリンクの中身の終わりが / なら、最後の名前を引く前に EISDIR (あってもなくても。Linux の
        // open_last_lookups)
        if last && must_dir && creat {
            return Err(-EISDIR);
        }
        if c.len() > 255 {
            return Err(crate::why::at(-ENAMETOOLONG, &w, &c));
        }
        let raw = match if last && excl { cur.lookup_fresh(&c) } else { cur.lookup(&c) } {
            Ok(r) => r,
            Err(e) if e == -ENOENT && last => return Ok(Resolved::Missing(cur, w, c)),
            Err(e) => return Err(crate::why::at(e, &w, &c)),
        };
        let next = cross_by(&w, raw.clone());
        let crossed = next.id() != raw.id();
        if crossed && no_xdev {
            return Err(-EXDEV);
        }
        if next.meta().mode & S_IFMT == S_IFLNK && (!last || follow) {
            if no_symlinks {
                return Err(crate::why::at(-ELOOP, &w, &c));
            }
            links += 1;
            if links > 40 {
                return Err(crate::why::at(-ELOOP, &w, &c));
            }
            next.may_follow()?;
            if last {
                may_follow_link(&m, &next.meta()).map_err(|e| crate::why::at(e, &w, &c))?;
            }
            if let Some((p, ino)) = next.magic_link() {
                if no_magic {
                    return Err(-ELOOP);
                }
                if beneath || in_root || (no_xdev && ino.id().0 != cur.id().0) {
                    return Err(-EXDEV);
                }
                let p = p.trim_start_matches('/').to_string();
                if todo.is_empty() {
                    if must_dir && !ino.meta().is_dir() {
                        return Err(-ENOTDIR);
                    }
                    return Ok(Resolved::Found(p, ino));
                }
                // /proc/self/fd/N/... : 開いているディレクトリから先を (その .. は、そのディレクトリの上)
                stack = alloc::vec![(p, ino, false)];
                at_root = false;
                continue;
            }
            let t = next.readlink()?;
            if t.is_empty() {
                return Err(-ENOENT);
            }
            if t.starts_with('/') {
                if beneath {
                    return Err(-EXDEV);
                }
                let r = if in_root { stack[0].clone() } else { proc_root()? };
                if no_xdev && r.1.id().0 != cur.id().0 {
                    return Err(-EXDEV);
                }
                if in_root {
                    stack.truncate(1);
                } else {
                    stack = alloc::vec![r];
                    at_root = true;
                }
            }
            // 最後の名前のリンクの中身が / で終わるなら、たどった先はディレクトリでなければならない (Linux の
            // lookup_last の LOOKUP_DIRECTORY。その中の最後のリンクもたどる)
            if todo.is_empty() && t.ends_with('/') {
                must_dir = true;
                follow = true;
            }
            // リンクの中身を、残りの前に
            for x in t.split('/').filter(|x| !x.is_empty()).rev() {
                todo.push_front(String::from(x));
            }
            continue;
        }
        stack.push((join(&w, &c), next, crossed));
    }
    let (w, i, _) = stack.pop().unwrap();
    if must_dir && !i.meta().is_dir() {
        return Err(-ENOTDIR);
    }
    Ok(Resolved::Found(w, i))
}

/// なければディレクトリを作りながら path をたどる (起動時用)
pub fn mkdir_p(path: &str, mode: u32) -> Result<InodeRef, i64> {
    let mut cur = cross(root());
    for c in path.split('/').filter(|c| !c.is_empty()) {
        cur = match cur.lookup(c) {
            Ok(n) => cross(n),
            // ないときだけ (読めないディスクに、同じ名前をもう 1 つ足さない)
            Err(e) if e == -ENOENT => cur.create(c, S_IFDIR | mode, NewNode::Dir)?,
            Err(e) => return Err(e),
        };
    }
    Ok(cur)
}

// ---- POSIX ACL (Linux の fs/posix_acl.c) ----
/// system.posix_acl_access と system.posix_acl_default の形 (版 2 の頭 4 バイトと、tag・perm・id の 8 バイトずつ)、
/// たしかめ (posix_acl_valid)、許し (posix_acl_permission)。ACL を持つファイルシステムは Inode::get_acl と set_acl で
pub mod acl {
    use super::Meta;
    use alloc::vec::Vec;

    pub const ACCESS: &str = "system.posix_acl_access";
    pub const DEFAULT: &str = "system.posix_acl_default";
    pub const USER_OBJ: u16 = 0x01;
    pub const USER: u16 = 0x02;
    pub const GROUP_OBJ: u16 = 0x04;
    pub const GROUP: u16 = 0x08;
    pub const MASK: u16 = 0x10;
    pub const OTHER: u16 = 0x20;
    /// USER と GROUP のほかの id (Linux の ACL_UNDEFINED_ID)
    const UNDEFINED_ID: u32 = u32::MAX;
    const VERSION: u32 = 2;
    const EINVAL: i64 = 22;
    const EOPNOTSUPP: i64 = 95;
    const EIO: i64 = 5;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Entry {
        pub tag: u16,
        pub perm: u16,
        /// USER は uid、GROUP は gid (カーネルの番号)
        pub id: u32,
    }

    /// 1 つ以上の entry (ないときは None で持つ)
    pub type Acl = Vec<Entry>;

    /// 名前の種類 (Linux の posix_acl_type): 0 は access、1 は default、ほかは None
    pub fn kind(name: &str) -> Option<usize> {
        match name {
            ACCESS => Some(0),
            DEFAULT => Some(1),
            _ => None,
        }
    }

    pub fn name(kind: usize) -> &'static str {
        if kind == 0 { ACCESS } else { DEFAULT }
    }

    /// xattr の形から (Linux の posix_acl_from_xattr): 4 バイトより短い・entry の半端は EINVAL、版が 2 でなければ
    /// EOPNOTSUPP、entry がなければ None、知らない tag と id が -1 (または id が写せない: map が None) の USER / GROUP は
    /// EINVAL。map は id をカーネルの番号に (uid か gid か)
    pub fn from_xattr(v: &[u8], map: &dyn Fn(bool, u32) -> Option<u32>) -> Result<Option<Acl>, i64> {
        if v.len() < 4 {
            return Err(-EINVAL);
        }
        if u32::from_le_bytes([v[0], v[1], v[2], v[3]]) != VERSION {
            return Err(-EOPNOTSUPP);
        }
        if (v.len() - 4) % 8 != 0 {
            return Err(-EINVAL);
        }
        let mut a = Vec::with_capacity((v.len() - 4) / 8);
        for e in v[4..].chunks_exact(8) {
            let tag = u16::from_le_bytes([e[0], e[1]]);
            let perm = u16::from_le_bytes([e[2], e[3]]);
            let mut id = u32::from_le_bytes([e[4], e[5], e[6], e[7]]);
            match tag {
                USER_OBJ | GROUP_OBJ | MASK | OTHER => {}
                USER | GROUP if id != UNDEFINED_ID => id = map(tag == USER, id).filter(|&k| k != UNDEFINED_ID).ok_or(-EINVAL)?,
                _ => return Err(-EINVAL),
            }
            a.push(Entry { tag, perm, id });
        }
        Ok(if a.is_empty() { None } else { Some(a) })
    }

    /// xattr の形に (Linux の posix_acl_to_xattr): USER と GROUP のほかの id は -1。map は id を見せる番号に
    pub fn to_xattr(a: &Acl, map: &dyn Fn(bool, u32) -> u32) -> Vec<u8> {
        let mut v = Vec::with_capacity(4 + 8 * a.len());
        v.extend_from_slice(&VERSION.to_le_bytes());
        for e in a {
            v.extend_from_slice(&e.tag.to_le_bytes());
            v.extend_from_slice(&e.perm.to_le_bytes());
            let id = match e.tag {
                USER | GROUP => map(e.tag == USER, e.id),
                _ => UNDEFINED_ID,
            };
            v.extend_from_slice(&id.to_le_bytes());
        }
        v
    }

    /// 書く ACL のたしかめ (Linux の posix_acl_valid): perm は rwx だけ、USER_OBJ、USER…、GROUP_OBJ、GROUP…、MASK、OTHER の
    /// 順で 1 つずつ (USER か GROUP があれば MASK が要る)。ちがえば EINVAL
    pub fn valid(a: &Acl) -> Result<(), i64> {
        let (mut state, mut needs_mask) = (USER_OBJ, false);
        for e in a {
            if e.perm & !7 != 0 {
                return Err(-EINVAL);
            }
            state = match e.tag {
                USER_OBJ if state == USER_OBJ => USER,
                USER if state == USER => {
                    needs_mask = true;
                    USER
                }
                GROUP_OBJ if state == USER => GROUP,
                GROUP if state == GROUP => {
                    needs_mask = true;
                    GROUP
                }
                MASK if state == GROUP => OTHER,
                OTHER if state == OTHER || (state == GROUP && !needs_mask) => 0,
                _ => return Err(-EINVAL),
            };
        }
        if state == 0 { Ok(()) } else { Err(-EINVAL) }
    }

    /// ACL で want (R/W/X) ができるか (Linux の posix_acl_permission): 持ち主は USER_OBJ、名前のある人は USER と MASK、
    /// 組 (GROUP_OBJ と GROUP。どれかが足りれば MASK と) に入っていれば組のもの (どれも足りなければだめ)、ほかは OTHER。
    /// 知らない tag や OTHER がなければ EIO。Ok(false) はだめ
    pub fn permission(a: &Acl, m: &Meta, c: &crate::cred::Cred, want: u32) -> Result<bool, i64> {
        let want = (want & 7) as u16;
        let in_group = |g: u32| c.fsgid == g || c.groups.contains(&g);
        let masked = |i: usize| match a[i + 1..].iter().find(|e| e.tag == MASK) {
            Some(mk) => a[i].perm & mk.perm & want == want,
            None => a[i].perm & want == want,
        };
        let mut found = false;
        for (i, e) in a.iter().enumerate() {
            match e.tag {
                USER_OBJ if m.uid == c.fsuid => return Ok(e.perm & want == want),
                USER_OBJ | MASK => {}
                USER if e.id == c.fsuid => return Ok(masked(i)),
                USER => {}
                GROUP_OBJ | GROUP if in_group(if e.tag == GROUP_OBJ { m.gid } else { e.id }) => {
                    found = true;
                    if e.perm & want == want {
                        return Ok(masked(i));
                    }
                }
                GROUP_OBJ | GROUP => {}
                OTHER => return Ok(!found && e.perm & want == want),
                _ => return Err(-EIO),
            }
        }
        Err(-EIO)
    }
}

// ---- 出来事の知らせ (Linux の fsnotify: fs/notify/fsnotify.c と include/linux/fsnotify.h) ----
/// ファイルの出来事 (作る、消す、書く、開く、閉じる、属性、名前を変える) を、見張るもの (inotify.rs) へ渡す入り口。core は
/// ここを呼び、inotify を名前で呼ばない (main.rs が register でつなぐ。つないでいなければ何もしない)。番号は Linux の
/// inotify と同じ (fsnotify の FS_* も同じ値)
pub mod notify {
    use super::{InodeRef, home};
    use core::sync::atomic::AtomicUsize;

    pub const IN_ACCESS: u32 = 0x1;
    pub const IN_MODIFY: u32 = 0x2;
    pub const IN_ATTRIB: u32 = 0x4;
    pub const IN_CLOSE_WRITE: u32 = 0x8;
    pub const IN_CLOSE_NOWRITE: u32 = 0x10;
    pub const IN_OPEN: u32 = 0x20;
    pub const IN_MOVED_FROM: u32 = 0x40;
    pub const IN_MOVED_TO: u32 = 0x80;
    pub const IN_CREATE: u32 = 0x100;
    pub const IN_DELETE: u32 = 0x200;
    pub const IN_DELETE_SELF: u32 = 0x400;
    pub const IN_MOVE_SELF: u32 = 0x800;
    pub const IN_ISDIR: u32 = 0x4000_0000;

    /// IN_ACCESS を待つ見張りの数 (0 でなければ、大きなロックなしの read はしない: file::fast_read_file)。数えるのは inotify
    pub static ACCESS_WATCHED: AtomicUsize = AtomicUsize::new(0);
    /// 作る・消すのできごと (IN_CREATE、IN_DELETE、IN_ATTRIB、IN_DELETE_SELF) を待つ見張りの数 (0 でなければ、大きなロック
    /// なしの作る・消す (fastdir.rs) はしない: できごとはふつうの道が出す)
    pub static NAME_WATCHED: AtomicUsize = AtomicUsize::new(0);

    /// 許しを待つできごと (fanotify の FAN_OPEN_PERM、FAN_ACCESS_PERM、FAN_OPEN_EXEC_PERM: Linux の FS_*_PERM)
    pub const FS_OPEN_PERM: u32 = 0x1_0000;
    pub const FS_ACCESS_PERM: u32 = 0x2_0000;
    pub const FS_OPEN_EXEC_PERM: u32 = 0x4_0000;
    /// exec で開いた (fanotify の FAN_OPEN_EXEC: Linux の FS_OPEN_EXEC。IN_OPEN といっしょに。inotify には見せない)
    pub const FS_OPEN_EXEC: u32 = 0x1000;
    /// マウントがついた・外れた (fanotify の FAN_MNT_ATTACH と FAN_MNT_DETACH: Linux の FS_MNT_ATTACH と FS_MNT_DETACH)
    pub const FS_MNT_ATTACH: u32 = 0x0100_0000;
    pub const FS_MNT_DETACH: u32 = 0x0200_0000;

    /// 許しを待てる fanotify のグループ (FAN_CLASS_CONTENT と PRE_CONTENT) の印の数 (数えるのは fanotify)。0 なら許しを
    /// 聞かない。開いたときに 0 だった口は、あとで印が置かれても読む許し (FAN_ACCESS_PERM) を聞かない (Linux の
    /// FMODE_NONOTIFY_PERM: file_set_fsnotify_mode_from_watchers。Linux はファイルシステムごとに数え、aios はみなで 1 つ)
    pub static PERM_WATCHED: AtomicUsize = AtomicUsize::new(0);
    /// 中身の前の許し (fanotify の FAN_PRE_ACCESS: Linux の FS_PRE_ACCESS) を待つ印の数 (数えるのは fanotify)。0 なら
    /// 開いた口は聞かない (OpenFile::hsm)、パスで切りつめるものも聞かない
    pub static PRE_WATCHED: AtomicUsize = AtomicUsize::new(0);
    pub const FS_PRE_ACCESS: u32 = 0x10_0000;

    /// 見張るもの (inotify.rs と fanotify.rs)
    pub trait Notify: Sync {
        /// 見張っているものがあるか
        fn active(&self) -> bool {
            false
        }
        /// ディレクトリの中の name で起きたこと (作る、消す、名前を変える)
        fn dir_event(&self, _dir: &InodeRef, _name: &str, _mask: u32, _cookie: u32) {}
        /// ディレクトリの中の name に、その inode (child) ができた・なくなった (IN_CREATE、IN_DELETE: Linux の fsnotify_create
        /// と fsnotify_delete。fanotify の FAN_REPORT_TARGET_FID はその inode も知らせる)
        fn entry_event(&self, dir: &InodeRef, name: &str, _child: &InodeRef, mask: u32) {
            self.dir_event(dir, name, mask, 0);
        }
        /// そのもの (dentry) に起きたこと (属性、切りつめ: Linux の fsnotify_change。入っているディレクトリと名前がわかれば
        /// 親にも知らせる fsnotify_parent): 親 (名前つき)、それからそのもの
        fn dentry_event(&self, parent: Option<(&InodeRef, &str)>, ino: &InodeRef, mask: u32) {
            if let Some((d, n)) = parent {
                self.dir_event(d, n, mask, 0);
            }
            self.self_event(ino, mask);
        }
        /// 名前を変えた (Linux の fsnotify_move): 元のディレクトリに MOVED_FROM、新しいディレクトリに MOVED_TO (同じ cookie)、
        /// 上書きしたもの (target) のリンクの数が変わった ATTRIB、動かしたものに MOVE_SELF
        fn rename_event(&self, od: &InodeRef, on: &str, nd: &InodeRef, nn: &str, moved: &InodeRef, target: Option<&InodeRef>) {
            let isdir = |i: &InodeRef| if i.meta().is_dir() { IN_ISDIR } else { 0 };
            let ck = self.cookie();
            self.dir_event(od, on, IN_MOVED_FROM | isdir(moved), ck);
            self.dir_event(nd, nn, IN_MOVED_TO | isdir(moved), ck);
            if let Some(t) = target {
                self.self_event(t, IN_ATTRIB | isdir(t));
            }
            self.self_event(moved, IN_MOVE_SELF | isdir(moved));
        }
        /// inode そのものに起きたこと
        fn self_event(&self, _ino: &InodeRef, _mask: u32) {}
        /// 開いたファイルに起きたこと (path は開いたときのパス、先頭 / なし)
        fn file_event(&self, _path: &str, _ino: &InodeRef, _mask: u32) {}
        /// 開いたファイルの中身が、開いた口を通さずに変わった (O_TRUNC、ftruncate: Linux の fsnotify_change。パスではなく
        /// dentry のできごとなので、fd で知らせる fanotify には届かない)。inotify には file_event と同じ
        fn change_event(&self, path: &str, ino: &InodeRef, mask: u32) {
            self.file_event(path, ino, mask);
        }
        /// inode がなくなった
        fn gone(&self, _ino: &InodeRef) {}
        /// rename の MOVED_FROM と MOVED_TO をつなぐ番号
        fn cookie(&self) -> u32 {
            0
        }
        /// IN_MODIFY を待っているものがあるか (ext4 が大きなロックなしの pwrite を許すまえに)
        fn modify_watched(&self) -> bool {
            false
        }
        /// fcntl の F_NOTIFY (dnotify)。files は呼んだプロセスのファイルの表
        fn dirnotify(&self, _fd: i32, _f: &crate::file::FileRef, _files: usize, _arg: u32) -> Result<i64, i64> {
            Err(-22)
        }
        /// fd を閉じた (Linux の dnotify_flush): その表の、そのファイル (file: 0 ならみな) の F_NOTIFY を外す
        fn closed(&self, _files: usize, _file: usize) {}
        /// 許しを待つできごと (mask は FS_*_PERM の 1 つ。path は開くときのパス、先頭 / なし): 見張る人が答えるまで眠る。
        /// だめなら負の errno
        /// range は中身の前の許し (FS_PRE_ACCESS) のファイルのどこか (offset, count)
        fn perm(&self, _path: &str, _ino: &InodeRef, _mask: u32, _range: Option<(u64, u64)>) -> Result<(), i64> {
            Ok(())
        }
        /// path の ino を開いた口が、中身の前の許しを聞くか
        fn pre_watched(&self, _path: &str, _ino: &InodeRef) -> bool {
            false
        }
        /// マウントの namespace ns (inode の番号) のマウント id (unique_mnt_id の番号) がついた・外れた (FS_MNT_*)
        fn mnt_event(&self, _ns: u64, _id: u64, _mask: u32) {}
    }

    /// F_NOTIFY の数 (0 なら fd を閉じるときに見ない)
    pub static DNOTIFY: AtomicUsize = AtomicUsize::new(0);

    struct NoNotify;

    impl Notify for NoNotify {}

    static NOTIFY: crate::cell::Early<&'static dyn Notify> = crate::cell::Early::new(&NoNotify);
    /// 2 つめの見張るもの (fanotify.rs。Linux の fsnotify の group の backend が inotify と fanotify のふたつあるように)
    static FAN: crate::cell::Early<&'static dyn Notify> = crate::cell::Early::new(&NoNotify);

    /// 起動のとき (main.rs) に見張るものをつなぐ (inotify と dnotify)
    pub fn register(n: &'static dyn Notify) {
        NOTIFY.set(n);
    }

    /// 起動のとき (main.rs) に 2 つめの見張るもの (fanotify) をつなぐ
    pub fn register_fan(n: &'static dyn Notify) {
        FAN.set(n);
    }

    pub fn active() -> bool {
        NOTIFY.val().active() || FAN.val().active()
    }

    pub fn self_event(ino: &InodeRef, mask: u32) {
        NOTIFY.val().self_event(ino, mask);
        FAN.val().self_event(ino, mask);
    }

    /// ディレクトリ dir の name に child ができた (IN_CREATE) かなくなった (IN_DELETE)。IN_ISDIR はついていてよい
    pub fn entry(dir: &InodeRef, name: &str, child: &InodeRef, mask: u32) {
        NOTIFY.val().entry_event(dir, name, child, mask);
        FAN.val().entry_event(dir, name, child, mask);
    }

    /// 名前のあるもの (dentry) の属性や中身が変わった: parent はそれが入っているディレクトリと名前 (わかれば)
    pub fn dentry(parent: Option<(&InodeRef, &str)>, ino: &InodeRef, mask: u32) {
        NOTIFY.val().dentry_event(parent, ino, mask);
        FAN.val().dentry_event(parent, ino, mask);
    }

    /// od の on を nd の nn に動かした (moved)。target は上書きしたもの (RENAME_EXCHANGE では None で、2 回呼ぶ)
    pub fn rename(od: &InodeRef, on: &str, nd: &InodeRef, nn: &str, moved: &InodeRef, target: Option<&InodeRef>) {
        NOTIFY.val().rename_event(od, on, nd, nn, moved, target);
        FAN.val().rename_event(od, on, nd, nn, moved, target);
    }

    /// 開いたファイルの入っているディレクトリと名前 (path は開いたときのパス: Linux の fsnotify_parent の dentry の親と
    /// d_name)。O_TMPFILE のもの ("DIR/#番号 (deleted)") は名前が "#番号" (Linux の d_tmpfile)。ほかの " (deleted)" の
    /// もの (memfd、System V の共有メモリ: 中のマウントのもの) は、入っているディレクトリがない
    pub fn parent(path: &str) -> Option<(InodeRef, alloc::string::String)> {
        let p = path.trim_start_matches('/');
        let p = match p.strip_suffix(" (deleted)") {
            Some(t) if t.rsplit('/').next().is_some_and(|n| n.starts_with('#')) => t,
            Some(_) => return None,
            None => p,
        };
        if p.is_empty() {
            return None;
        }
        // 印のところそのもの (ほかの namespace の根、はなれたマウントの根) には、親がない
        if home::plain(p).is_empty() {
            return None;
        }
        super::parent_of("", p).ok()
    }

    pub fn file_event(path: &str, ino: &InodeRef, mask: u32) {
        NOTIFY.val().file_event(path, ino, mask);
        FAN.val().file_event(path, ino, mask);
    }

    pub fn change_event(path: &str, ino: &InodeRef, mask: u32) {
        NOTIFY.val().change_event(path, ino, mask);
        FAN.val().change_event(path, ino, mask);
    }

    pub fn gone(ino: &InodeRef) {
        NOTIFY.val().gone(ino);
        FAN.val().gone(ino);
    }

    /// リンクが 0 になったのに、まだ開いている口 (OpenFile: O_PATH も) がある inode と、その口の数。最後の口を閉じた
    /// ときに gone (DELETE_SELF と IGNORED: Linux は file が dentry を持つあいだ d_delete が inode を外さず、最後の
    /// dput の dentry_unlink_inode で fsnotify_inoderemove)。写し (mmap) と cwd は数えない。大きなロックなしの open
    /// (file::fast_open) も見るので、自分のロックで守る。持ったまま gone は呼ばない
    struct Later(alloc::vec::Vec<(InodeRef, usize)>);
    // 入れるのと取りだすのは大きなロックの中だけで、ロックなしの側は id を見て数を足すだけ (Rc の数は変えない)
    unsafe impl Send for Later {}
    static GONE_LATER: crate::spinlock::SpinLock<Later> = crate::spinlock::SpinLock::new(Later(alloc::vec::Vec::new()));
    /// GONE_LATER の長さ (0 なら開く・閉じるで見ない)
    static GONE_PENDING: AtomicUsize = AtomicUsize::new(0);

    /// ファイルが消えた (リンクが 0): 開いている口がなければいま gone、あれば最後の口を閉じたとき (closed)。見張りが
    /// なければ何もしない
    pub fn gone_when_closed(ino: &InodeRef) {
        if !active() {
            return;
        }
        let id = ino.id();
        // 開いたファイル (dup や fork で同じものがいくつもの fd にあっても 1 つ)
        let mut seen: alloc::vec::Vec<*const crate::file::OpenFile> = alloc::vec::Vec::new();
        crate::proc::each_open_file(|of| {
            if of.node().is_some_and(|(i, _)| i.id() == id) && !seen.contains(&(of as *const _)) {
                seen.push(of);
            }
        });
        if seen.is_empty() {
            return gone(ino);
        }
        GONE_LATER.lock().0.push((ino.clone(), seen.len()));
        GONE_PENDING.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }

    /// 消えるのを待っている inode を開いた (/proc/PID/fd からなど)
    pub fn node_opened(ino: &InodeRef) {
        if GONE_PENDING.load(core::sync::atomic::Ordering::Relaxed) == 0 {
            return;
        }
        if let Some(e) = GONE_LATER.lock().0.iter_mut().find(|(i, _)| i.id() == ino.id()) {
            e.1 += 1;
        }
    }

    /// 口を閉じた (OpenFile を捨てた): 消えるのを待っている inode の最後の口なら gone
    pub fn node_closed(ino: &InodeRef) {
        if GONE_PENDING.load(core::sync::atomic::Ordering::Relaxed) == 0 {
            return;
        }
        let mut later = GONE_LATER.lock();
        let list = &mut later.0;
        let Some(k) = list.iter().position(|(i, _)| i.id() == ino.id()) else { return };
        list[k].1 -= 1;
        if list[k].1 == 0 {
            let (i, _) = list.swap_remove(k);
            GONE_PENDING.fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
            drop(later);
            gone(&i);
        }
    }

    pub fn modify_watched() -> bool {
        NOTIFY.val().modify_watched() || FAN.val().modify_watched()
    }

    pub fn dirnotify(fd: i32, f: &crate::file::FileRef, files: usize, arg: u32) -> Result<i64, i64> {
        NOTIFY.val().dirnotify(fd, f, files, arg)
    }

    /// 許しを待つできごと (開く、読む、exec で開く: Linux の fsnotify_open_perm と fsnotify_file_area_perm)。許しを待つ
    /// グループがなければすぐ Ok
    pub fn perm(path: &str, ino: &InodeRef, mask: u32) -> Result<(), i64> {
        if PERM_WATCHED.load(core::sync::atomic::Ordering::Relaxed) == 0 {
            return Ok(());
        }
        FAN.val().perm(path.trim_start_matches('/'), ino, mask, None)
    }

    /// 中身の前の許し (fanotify の FAN_PRE_ACCESS: Linux の fsnotify_pre_content): ファイルの pos から count (切りつめる
    /// ものは新しい長さから 0) を、ページの境目にそろえて (はじめは切りさげ、終わりは切りあげ: Linux 7.4 で見たもの。
    /// ページの中の 0 バイトは 1 ページ、境目の 0 バイトは 0) 聞く。待つ印がなければすぐ Ok
    pub fn pre(path: &str, ino: &InodeRef, pos: u64, count: usize) -> Result<(), i64> {
        if PRE_WATCHED.load(core::sync::atomic::Ordering::Relaxed) == 0 {
            return Ok(());
        }
        const PAGE: u64 = 4096;
        let start = pos & !(PAGE - 1);
        let end = pos.saturating_add(count as u64).saturating_add(PAGE - 1) & !(PAGE - 1);
        FAN.val().perm(path.trim_start_matches('/'), ino, FS_PRE_ACCESS, Some((start, end - start)))
    }

    /// path の ino を開いた口が、中身の前の許しを聞くか (開くときに決める: Linux の FMODE_FSNOTIFY_HSM)
    pub fn pre_watched(path: &str, ino: &InodeRef) -> bool {
        PRE_WATCHED.load(core::sync::atomic::Ordering::Relaxed) != 0 && FAN.val().pre_watched(path, ino)
    }

    /// マウントのできごと (fanotify だけ: Linux の fsnotify_mnt)
    pub fn mnt(ns: u64, id: u64, mask: u32) {
        FAN.val().mnt_event(ns, id, mask);
    }

    pub fn closed(files: usize, file: usize) {
        if DNOTIFY.load(core::sync::atomic::Ordering::Relaxed) != 0 {
            NOTIFY.val().closed(files, file);
        }
    }
}
