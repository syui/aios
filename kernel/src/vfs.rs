// VFS: ファイルシステムの共通の形と、パスの探索、マウント
use crate::cell::StoreMb;
use crate::cell::Bkl;
use crate::home::{self, Spot, Text};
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
/// ファイルのページを読むときの、先読みの知らせ: とびとび (Linux の VM_RAND_READ (MADV_RANDOM) と FMODE_RANDOM
/// (POSIX_FADV_RANDOM))、つづけて (VM_SEQ_READ と POSIX_FADV_SEQUENTIAL)、VM_EXEC、写しのファイルのページの範囲 [first, end)、read の
/// 頼んだ、ここからののこりのページの数 (want。0 なら、写したところのフォルト)
#[derive(Clone, Copy, Default)]
pub struct FaultRa {
    pub rand: bool,
    pub seq: bool,
    pub exec: bool,
    pub first: u64,
    pub end: u64,
    pub want: usize,
}

impl FaultRa {
    pub const NONE: FaultRa = FaultRa { rand: false, seq: false, exec: false, first: 0, end: 0, want: 0 };
}

/// cachestat が 1 度に見るページのまど: from から SPAN ページの、あるもの、汚れたもの、書いているもの、捨てたものの印
pub struct CacheBits {
    pub from: u64,
    /// 数えるところ (この中だけ)
    first: u64,
    last: u64,
    bits: [[u64; CacheBits::SPAN as usize / 64]; CacheBits::KINDS],
}

impl CacheBits {
    pub const SPAN: u64 = 1024;
    pub const HAVE: usize = 0;
    pub const DIRTY: usize = 1;
    pub const WRITEBACK: usize = 2;
    /// メモリが足りなくて捨てたもの、そのうちさっきのもの (メモリにあれば数えない)
    pub const EVICTED: usize = 3;
    pub const RECENT: usize = 4;
    pub const KINDS: usize = 5;

    /// first から last (含む) のうち、at のあるまど
    pub fn new(at: u64, first: u64, last: u64) -> CacheBits {
        CacheBits { from: at & !(Self::SPAN - 1), first, last, bits: [[0; Self::SPAN as usize / 64]; Self::KINDS] }
    }

    /// まどの終わりの次
    pub fn end(&self) -> u64 {
        self.from + Self::SPAN
    }

    pub fn set(&mut self, kind: usize, page: u64) {
        if page >= self.from.max(self.first) && page < self.end() && page <= self.last {
            let i = page - self.from;
            self.bits[kind][i as usize / 64] |= 1 << (i % 64);
        }
    }

    pub fn count(&self, kind: usize) -> u64 {
        let gone = kind >= Self::EVICTED;
        self.bits[kind].iter().zip(&self.bits[Self::HAVE]).map(|(b, have)| (b & if gone { !have } else { !0 }).count_ones() as u64).sum()
    }
}

/// 割りあて 1 つ (quota.rs): 使った量 (バイト) と inode の数、それぞれのかたい上限とやわらかい上限 (0 はなし。やわらかいものは覚えて見せるだけ)
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Quota {
    pub space: u64,
    pub inodes: u64,
    pub bhard: u64,
    pub bsoft: u64,
    pub ihard: u64,
    pub isoft: u64,
}

pub trait Inode {
    /// (ファイルシステムの番号, inode 番号)
    fn id(&self) -> (usize, u64);
    fn meta(&self) -> Meta;
    /// meta と同じもの。stat の答えに (tmpfs は、見られた時刻と同じものを、つぎに変えたときにつけない)
    fn stat_meta(&self) -> Meta {
        self.meta()
    }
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
    /// ファイルの終わりの先 (同じページの中) は 0 にしてある。ページで持たないもの (procfs、ブロックがページでないもの) は ENODEV。
    /// ra は、ディスクから読むなら、どれだけいっしょに読むか
    fn page_frame(&self, _foff: usize, _alloc: bool, _ra: &FaultRa) -> Result<Option<*mut u8>, i64> {
        Err(-ENODEV)
    }
    /// いまの大きさを f に。f が終わるまで、だれもこのファイルを伸ばさない (大きなロックなしの書きたし (fast_append) も): 終わりの
    /// 先を 0 にするものは、読んだ大きさのあとに伸びると、足したばかりの中身を消す。f は眠らない
    fn size_held(&self, f: &mut dyn FnMut(usize)) {
        f(self.meta().size as usize)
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
    /// NOREUSE 5。readahead(2) と madvise の WILLNEED も WILLNEED で)。off から len バイト (0 なら終わりまで)。WILLNEED で
    /// 読んでおくもの (ext4) と、先読みを自分でするもの (FUSE: Linux の generic_fadvise)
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
    /// text を分けて作る: at から (はじめは 0) 作れた分と、つづきの at (None なら終わり)。長くなるもの (maps、smaps) が、読まれる
    /// 分だけ作るように (Linux の seq_file の start と next)
    fn text_part(&self, _at: usize) -> Option<Result<(String, Option<usize>), i64>> {
        self.text().map(|r| r.map(|s| (s, None)))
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
    /// w のまど (CacheBits) の中で、メモリにあるページと、まだ書いていないもの、いま書いているものに印 (cachestat)。
    /// 答えは、まどの先で次にページのありそうなところ (なければ u64::MAX)。vm.rs の写しの表の分は呼ぶほうが足す
    fn cache_bits(&self, _w: &mut CacheBits) -> u64 {
        u64::MAX
    }
    /// ファイルハンドル (name_to_handle_at。Linux の export_operations の encode_fh): (種類, 中身)。parent は
    /// AT_HANDLE_CONNECTABLE のディレクトリでないもの (親も入れる)。作れないファイルシステムは None
    fn encode_fh(&self, _parent: Option<&InodeRef>) -> Option<(i32, Vec<u8>)> {
        None
    }
    /// ディレクトリを作ってそのまま開くこと (open の O_CREAT | O_DIRECTORY) ができないファイルシステムか (Linux の
    /// SB_I_NO_ATOMIC_MKDIR: FUSE)。名前を引く前に EOPNOTSUPP
    fn no_atomic_mkdir(&self) -> bool {
        false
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

    /// ファイルシステムごとの、マウントのしかたの印 (MARK_*。立てるだけ)。大きなロックなしの道が、マウントを見ずにすむか
    // [lockless]
    fn marks(&self) -> Option<&core::sync::atomic::AtomicU8> {
        None
    }

    /// stat_meta を、大きなロックなしの fstat から (ext4 と tmpfs。ディスクを待つなら None)
    // [lockless]
    fn fast_meta(&self) -> Option<Meta> {
        None
    }
    /// meta を、大きなロックなしの read と getdents (vfs::atime_fresh) と lseek から
    // [lockless]
    fn peek_meta(&self) -> Option<Meta> {
        self.fast_meta()
    }
    /// 大きなロックなしの mmap (vm::fast_mmap_file) から: 同じファイルをさす新しい InodeRef と、いまの Meta。返す Rc は
    /// だれとも分けていない新しいもの (大きなロックなしの道で、分けている Rc の数を変えないため)。作れなければ None
    /// (ふつうの道で)。ext4 だけ
    // [lockless]
    fn fast_dup(&self) -> Option<(InodeRef, Meta)> {
        None
    }

    /// 大きなロックなしの write (file::fast_write_file) から: off (None は O_APPEND: いまの終わり) がファイルの終わりのとき、
    /// buf を書きたす。(書いた数, 書いたあとの位置)。ふつうの道と同じ答えになるときだけ (ext4 と、どの位置でも書く tmpfs)。
    /// ほかは None (なにも変えずに: ふつうの道が書く)
    // [lockless]
    fn fast_append(&self, _off: Option<usize>, _buf: &[u8]) -> Option<(usize, usize)> {
        None
    }

    /// 大きなロックなしの read と pread (file::read_now) から: off から len バイト (終わりまで) を、ユーザーの va へ。ページキャッシュを
    /// 通らない tmpfs だけ。写っていないページがあれば None (はじめのほうは書いたかもしれない)
    // [lockless]
    fn fast_read(&self, _pt: &crate::vm::PageTable, _off: usize, _va: usize, _len: usize) -> Option<usize> {
        None
    }

    /// 開いたファイルを大きなロックなしで落としてよいか (file::fast_drop)。よければ、落とし終わるまで持つロック (そのあいだ、
    /// 答えは変わらない)。ext4 と tmpfs の、消したが使われていたもの (最後の 1 つが片づける) でないものだけ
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
    /// 新しくマウントすると、かくしてあるものが見えるかもしれない根か (Linux の SB_I_USERNS_VISIBLE: proc と sysfs。not_revealing)
    fn reveals(&self) -> bool {
        false
    }

    /// 付けなおし (mount -o remount) の data (Linux の fs_context_operations の reconfigure): tmpfs と proc だけ。ほかは見ない
    fn reconfigure(&self, _data: &str) -> Result<(), i64> {
        Ok(())
    }

    fn truncate(&self, len: usize) -> Result<(), i64>;
    fn readlink(&self) -> Result<String, i64>;

    fn lookup(&self, name: &str) -> Result<InodeRef, i64>;
    /// . と .. は含めない
    fn readdir(&self) -> Result<Vec<DirEntry>, i64>;
    /// readdir_offsets の、位置が名前のハッシュで、. と .. もふくむもの (ext4 の dir_index)。終わりの位置は i64::MAX
    fn readdir_hashed(&self, _pos: u64, _f: &mut dyn FnMut(u64, &str, u64, u32) -> bool) -> Option<Result<(), i64>> {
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
    /// RENAME_WHITEOUT: rename して、元の名前に文字の装置の 0:0 (overlayfs の「消した」の印) をのこす。1 つの操作で: 印を
    /// 作れなければ (ENOSPC など) 名前も変えない。答えはその印 (サーバーが作る FUSE は None)。できないファイルシステムは EINVAL
    fn rename_whiteout(&self, _old: &str, _newdir: &InodeRef, _new: &str) -> Result<Option<InodeRef>, i64> {
        Err(crate::why::inval())
    }
    /// RENAME_NOREPLACE: 先がないのは呼ぶほうが見てある。ほかの機械も変えられるもの (FUSE) は、サーバーにも言う
    fn rename_noreplace(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        self.rename(old, newdir, new)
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

    /// sync と syncfs のおしまいに (sync のあと、眠ってよいところで): ジャーナルにあるだけのものを、本当の場所へも
    fn sync_place(&self) -> Result<(), i64> {
        Ok(())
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
    /// まだ書いていないものがたまりすぎているので、wrote ブロック書いた人を待たせるか (balance_dirty)
    fn brake(&self, _wrote: u32) -> Option<Brake> {
        None
    }
    /// 書きなおして閉じたファイルの中身がたまりすぎていれば、書く (write_at_exit の印のついた人が、balance_dirty で)。答えは、書いたか
    fn write_closed_data(&self) -> bool {
        false
    }
    /// たまりすぎて上限をこえていれば、減るまで待つ。だれも書き出していなければ、自分で眠って書く (balance_dirty)
    fn make_room(&self) {}
    /// ファイルの大きさの上限 (Linux の s_maxbytes。fallocate の EFBIG、sendfile の EOVERFLOW)。既定は
    /// MAX_LFS_FILESIZE (tmpfs、パイプなど)
    fn max_bytes(&self) -> u64 {
        i64::MAX as u64
    }
    /// まだディスクに書いていないものを、このファイルシステムのものみな書く (sync、syncfs)
    fn sync(&self) -> Result<(), i64> {
        Ok(())
    }
    /// sync は、ルートのディスクのほかに書くもの (USB のメモリなど) か: ときどきの書き出しは、そのためのスレッドで (Helper)
    fn own_flusher(&self) -> bool {
        false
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
    /// 待ちの目もりのファイルの、開いた口 (psi.rs: 書いたしらせを poll で待つ)
    fn tap(&self) -> Option<&crate::psi::Tap> {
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
    /// project の番号 (Linux の i_projid: quota.rs)。持たないものは 0
    fn projid(&self) -> u32 {
        0
    }
    /// このファイルシステムの、project の番号 id の割りあて (set があれば変えてから)。next なら id か、つぎに大きい番号のもの。割りあてを
    /// 持たないファイルシステムと、つぎがなければ None
    fn project_quota(&self, _id: u32, _next: bool, _set: Option<&dyn Fn(&mut Quota)>) -> Option<(u32, Quota)> {
        None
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
    /// ready を、眠ったあとにもう 1 度 (proc::ready_together): 捨てられたものを読むだけで、書き残しが減るのは待たない
    fn ready_again(&self, _what: Soon) {}
    // ---- 呼ぶと眠るもの (FUSE: 答えはサーバーから。fuse.rs) ----
    /// 書けないファイルシステムか (ntfs3): 書けるように付けなおしても、読むだけのまま (Linux の squashfs_reconfigure)
    fn always_ro(&self) -> bool {
        false
    }
    /// 書けるように付けなおせるか (mount -o remount,rw。Linux の s_op->reconfigure が断るもの)
    fn may_write(&self) -> Result<(), i64> {
        Ok(())
    }
    /// のっているディスクが、なくなったか (書き出しは、いつもしくじる)
    fn gone(&self) -> bool {
        false
    }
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
    /// FIEMAP: ファイルの [from, to) バイトのうち、はじめのいくつかのブロックの並びと、見おわった位置 (つづきはそこから)。xattr なら、
    /// 拡張属性のあるところ。None は持たない (EOPNOTSUPP)
    fn fiemap(&self, _xattr: bool, _from: u64, _to: u64) -> Option<Result<(Vec<Piece>, u64), i64>> {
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
    /// 使っている人がいても、もう書かせない (on。いまあるものは書いて、きれいに止めてから) か、また書いてよい。ディスクのものでなければ
    /// false (強いて読むだけに: emergency_remount)
    fn seal(&self, _on: bool) -> bool {
        false
    }
    /// umount2 の MNT_FORCE: 外せるかを見る前に (Linux の umount_begin: FUSE はつながりを切り、答えを待つ人を起こす)
    fn umount_begin(&self) {}
}

/// FIEMAP の、ひとつづきのブロック: ファイルの中の位置、ディスクの上の位置、長さ (どれもバイト)、印 (Linux の FIEMAP_EXTENT_*)
#[derive(Clone, Copy)]
pub struct Piece {
    pub logical: u64,
    pub physical: u64,
    pub len: u64,
    pub flags: u32,
}

/// これからするもの (Inode::ready)。書きかえる操作の中はひとつづきで、途中では眠れないので、要るブロックは先に、許しを
/// 見るより前に (見てから眠ると、そのあいだに変わる) 読んでおく
#[derive(Clone, Copy)]
pub enum Soon<'a> {
    /// このディレクトリの中の name を引いて、その inode を書く
    Look(&'a str),
    /// name を、同じファイルシステムのほかのディレクトリ (inode の番号) へ動かす: Look と、ディレクトリなら、その .. (書きかえる)
    /// と、行き先から根までの .. (自分の下へ動かすのでないか)
    Move(&'a str, u64),
    /// name を作る (dir ならディレクトリか、ブロックのいるもの)
    Create(&'a str, bool),
    /// name を消す
    Remove(&'a str),
    /// name を、もうある inode の名前にする (あれば上書き: rename の行き先)
    Replace(&'a str),
    /// 一覧を読む
    List,
    /// この位置のページを、知らせのとおりに読む (ページで持たないもの: 写したところのフォルト)
    Read(usize, FaultRa),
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
    /// 名前のもうないこの inode を、ブロックごと返す
    Gone,
}

/// ready か、2 度めからは ready_again (proc::ready_together の中で)
pub fn ready_or_again(ino: &InodeRef, what: Soon, again: bool) {
    if again { ino.ready_again(what) } else { ino.ready(what) }
}

impl Soon<'_> {
    /// 書きかえるものか (読んだ時刻のほかを)
    pub fn changes(&self) -> bool {
        !matches!(self, Soon::Look(_) | Soon::Move(..) | Soon::List | Soon::Read(..) | Soon::Xattr(false))
    }
}

/// カーネルの中だけの戻り値: ディスクを眠って待つあいだにファイルシステムが書きかえられたので、読みを
/// 頭からやりなおす (extfs の with_block → file::read_sleepable がやりなおす。ユーザーには返さない)
pub const ERETRY: i64 = 512;
/// カーネルの中だけの戻り値: 調べてから変えるまでのあいだに待ったので、システムコールを頭からやりなおす (Linux の retry_deleg と
/// ERESTARTNOINTR。syscall::dispatch がやりなおす。ユーザーには返さない)
pub const ERESTART: i64 = 513;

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

/// 封じた memfd に書ける長さ (Linux の shmem_write_begin はページごとに見るので、伸びないところまでのページは書く)。
/// 書けなければ EPERM
pub fn write_sealed(ino: &InodeRef, off: usize, len: usize) -> Result<usize, i64> {
    const F_SEAL_GROW: u32 = 4;
    const F_SEAL_WRITE: u32 = 8;
    const F_SEAL_FUTURE_WRITE: u32 = 0x10;
    let Some(s) = ino.seals() else { return Ok(len) };
    if len > 0 && s & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0 {
        return Err(-EPERM);
    }
    if s & F_SEAL_GROW == 0 {
        return Ok(len);
    }
    match ino.meta().size as usize {
        size if off + len <= size => Ok(len),
        size if off < size & !0xfff => Ok((size & !0xfff) - off),
        _ => Err(-EPERM),
    }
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
    if if sleep { crate::proc::io_restart(|| ino.may_have_xattrs()) } else { ino.may_have_xattrs() } {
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

static NEXT_FS: Bkl<usize> = Bkl::new(0);
/// なくなったファイルシステム (fs_gone)。その記録は、つぎに作るときに捨てる
static GONE_FS: crate::spinlock::SpinLock<Vec<usize>> = crate::spinlock::SpinLock::new(Vec::new());

/// ファイルシステム fs がなくなった (その Drop から。大きなロックの外でも)
pub fn fs_gone(fs: usize) {
    GONE_FS.lock().push(fs);
}

pub fn new_fs_id() -> usize {
    let gone = core::mem::take(&mut *GONE_FS.lock());
    for fs in gone {
        FS_OPTS.get().remove(&fs);
        FS_OWNER.get().remove(&fs);
        SB_RO.get().remove(&fs);
    }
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

/// st_dev が dev のファイルシステムの番号 (ブロックデバイスの上のものは、いちばん新しいもの)
// [lockless]
pub fn dev_fs(dev: u64) -> Option<usize> {
    use core::sync::atomic::Ordering::{Acquire, Relaxed};
    let (ma, mi) = decode_dev(dev);
    if ma == 0 {
        return mi.checked_sub(ANON_MINOR).map(|fs| fs as usize);
    }
    let want = ma << 20 | mi & 0xfffff;
    FS_DEV[..FS_DEVS.load(Acquire)].iter().map(|a| a.load(Relaxed)).find(|v| *v as u32 == want).map(|v| (v >> 32) as usize)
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
    let ns = init_mnt();
    *ns.list.borrow_mut() = alloc::vec![Rc::new(Mount::new(r, source, fstype, false, 0))].into();
    mounts_changed(&ns);
}

/// いまのプロセスの namespace の / (aios の / は、いつも、いちばん上にかぶせたもの)
pub fn root() -> InodeRef {
    let ns = current_mnt();
    let l = ns.list.borrow();
    l.get(l.deepest("", false)).map(|m| m.root.clone()).expect("no root filesystem")
}

// ---- マウント表と、マウントの namespace ----
// マウントは「ディレクトリの上に、ほかの根をかぶせる」こと。表は namespace ごと (CLONE_NEWNS で写す)。
//
// ものの場所は (マウント, その根からのパス) で決まる (Linux の struct path)。マウント先も (親のマウント, その根からのパス)。
// だから、表は木になる: パスをたどって渡るのは、いまいるマウントの子だけで、.. は親のマウント先へもどる。はじめの根から見た名前
// (target) は、そこから作る覚えで、上にほかのものをかぶせれば、同じ名前がそちらを指す (見えなくなったものの文字は home.rs)

#[derive(Clone)]
pub struct Mount {
    /// マウントの番号 (mountinfo、statx の stx_mnt_id、fdinfo の mnt_id。namespace を写すと新しい番号)
    pub id: u32,
    /// 親のマウント (Linux の mnt_parent)。親のないもの (namespace の根、はなれたマウントの根、外したもの) は自分
    pub parent: u32,
    /// マウント先: 親のマウントの根からのパス (先頭 / なし)
    point: Text,
    /// マウント先 (ディレクトリかファイル) の id と、それを持っていること (Linux の mountpoint の dentry: 番号がほかのものに
    /// 使いまわされず、大きなロックなしの unlink (ExtFs::fast_unlink) は、だれかの持っているものを消さない)
    at: (usize, u64),
    on: Option<InodeRef>,
    pub root: InodeRef,
    /// root がそのファイルシステムのどこか (mountinfo の 4 つめ。bind マウントでなければ "/")
    pub root_path: Rc<Text>,
    /// もと (bind マウントは、もとのファイルシステムのもの: Linux と同じ)
    pub source: Rc<Text>,
    /// 木の根からのマウント先 (先頭 / なし): 親の target と point から (settle)
    pub target: Text,
    pub fstype: Rc<Text>,
    /// 読むだけ (MS_RDONLY): この下では作る・消す・書くは EROFS
    pub ro: bool,
    /// ほかのマウントの印 (Linux の MOUNT_ATTR_*: ATTR_NOSUID など。読むだけは ro に)
    pub attrs: u32,
    /// 外せない印 (Linux の MNT_LOCK_*: 特権のない人が写したマウントの namespace へ、外から受けついだもの: lock_attrs)。
    /// ATTR_ATIME があれば atime のしかたも変えられない
    locked: u32,
    /// 外せない、動かせない (Linux の MNT_LOCKED: 同じく受けついだもの。外すと、下にかくれているものが見えてしまう)
    fixed: bool,
    /// namespace を写したときの、もとの番号 (follow)
    origin: u32,
    _one: One,
}

/// Mount があるあいだ、その番号 (new_mnt_id の新しいもの) を、使っている数の表に (mntuse.rs)
struct One(u32);

impl One {
    fn new(id: u32) -> One {
        crate::mntuse::born(id);
        One(id)
    }
}

impl Clone for One {
    fn clone(&self) -> One {
        crate::mntuse::again(self.0);
        One(self.0)
    }
}

impl Drop for One {
    fn drop(&mut self) {
        crate::mntuse::gone(self.0);
    }
}

/// 1 つの namespace のマウントの数の上限 (Linux の fs.mount-max)
pub static MOUNT_MAX: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(100000);

/// n こある表に add こ足してよいか (Linux の count_mounts)。特権のない人は、どの表のものも合わせて、カーネルのヒープの 4 KiB に 1 つまで
/// (aios がえらんだちがい (mount-total): Linux は cgroup の memory.max に数えて止める)
fn room(n: usize, add: usize) -> Result<(), i64> {
    use core::sync::atomic::Ordering::Relaxed;
    if n + add > MOUNT_MAX.load(Relaxed) || crate::mntuse::all() + add > crate::heap::max_total() / 4096 && !global_admin() {
        return Err(-ENOSPC);
    }
    // 表の索引 (Index、Seen) や知らせの並びは、しくじれないところで、表の長さだけのひとかたまりを取る
    crate::heap::may((n + add) * 128)
}

impl Mount {
    fn new(root: InodeRef, source: &str, fstype: &str, ro: bool, attrs: u32) -> Mount {
        note_attrs(attrs, &root);
        let id = new_mnt_id();
        let text = |s: &str| Rc::new(Text::from(String::from(s)));
        Mount { id, parent: id, point: Text::default(), at: (0, 0), on: None, root, root_path: text("/"), source: text(source), target: Text::default(), fstype: text(fstype), ro, attrs, locked: 0, fixed: false, origin: 0, _one: One::new(id) }
    }

    fn fs(&self) -> usize {
        self.root.id().0
    }

    /// 親のないものか
    fn is_top(&self) -> bool {
        self.parent == self.id
    }

    /// 親からはなす
    fn detach(&mut self) {
        (self.parent, self.at, self.on, self.fixed) = (self.id, (0, 0), None, false);
        (self.point, self.target) = Default::default();
    }

    /// マウント先の名前 (パスの終わり)。p は親のマウント
    fn point_name<'a>(&'a self, p: &'a Mount) -> &'a str {
        let at = if self.point.is_empty() { &**p.root_path } else { &*self.point };
        at.rsplit('/').next().unwrap_or("")
    }

    /// 中の rel の、ファイルシステムの中のパス (先頭 / なし)
    fn place(&self, rel: &str) -> String {
        join_rel(self.root_path.trim_matches('/'), rel)
    }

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

/// ファイルシステムによらないオプションの名前 (mount の印が決める。受けるだけ)
pub fn generic_opt(k: &str) -> bool {
    matches!(k, "ro" | "rw" | "sync" | "async" | "dirsync" | "lazytime" | "nolazytime" | "mand" | "nomand" | "source")
}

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

/// マウントの表: はじめが根で、親はいつも子より前。引くための索引は、書きかえるとき (deref_mut) に捨てて、つぎに引くときに作る。
/// マウントは写しのあいだで分けあい、変えるものだけ写す (edit)
#[derive(Clone, Default)]
struct Table {
    all: Vec<Rc<Mount>>,
    /// 番号、親とマウント先、親とマウント先の inode から
    index: core::cell::OnceCell<Index>,
    /// マウント先の inode と、その名前から (消すとき、名前を変えるとき: mounts_on)
    under: core::cell::OnceCell<Index>,
    seen: core::cell::OnceCell<Seen>,
    /// マウント先と、マウントの根までに通るディレクトリの名前の印 (名前を変えるとき: touched)
    roads: core::cell::OnceCell<Vec<u64>>,
}

impl core::ops::Deref for Table {
    type Target = Vec<Rc<Mount>>;
    fn deref(&self) -> &Vec<Rc<Mount>> {
        &self.all
    }
}

impl core::ops::DerefMut for Table {
    fn deref_mut(&mut self) -> &mut Vec<Rc<Mount>> {
        (self.index, self.under, self.seen, self.roads) = Default::default();
        &mut self.all
    }
}

impl From<Vec<Rc<Mount>>> for Table {
    fn from(all: Vec<Rc<Mount>>) -> Table {
        Table { all, ..Default::default() }
    }
}

impl Table {
    const EMPTY: Table = Table { all: Vec::new(), index: core::cell::OnceCell::new(), under: core::cell::OnceCell::new(), seen: core::cell::OnceCell::new(), roads: core::cell::OnceCell::new() };

    /// i 番めを変える
    fn edit(&mut self, i: usize) -> &mut Mount {
        Rc::make_mut(&mut (**self)[i])
    }

    /// 鍵 key のもので、hit なもの (はじめの 1 つ)
    fn find(&self, key: u64, hit: impl Fn(&Mount) -> bool) -> Option<usize> {
        let keys = |m: &Mount| [Index::id(m.id), Index::spot(Index::hash(&m.point), m.parent), Index::at(m.at, m.parent)];
        self.index.get_or_init(|| Index::of(&self.all, keys)).find(key, |i| hit(&self.all[i]))
    }

    /// マウント先の inode か名前の鍵 key のものを、みな hit に (true なら、そこまで)
    fn find_under(&self, key: u64, mut hit: impl FnMut(&Mount) -> bool) -> bool {
        let keys = |m: &Mount| [Index::at(m.at, 0), Index::name(m.at.0, self.by_id(m.parent).map_or("", |p| m.point_name(&self.all[p])))];
        self.under.get_or_init(|| Index::of(&self.all, keys)).find(key, |i| hit(&self.all[i])).is_some()
    }

    /// 名前の変わるもの (steps) が、マウント先か bind のもとか、そこまでに通るディレクトリか (かもしれないなら true)
    fn touched(&self, steps: &[Shift]) -> bool {
        // (ファイルシステム, その中のパス) の、はじめから / ごとの印を、みな f に
        fn each(fs: usize, path: &str, n: usize, mut f: impl FnMut(usize, u64)) {
            let mut h = fs as u64 + 1;
            for (i, &c) in path.as_bytes().iter().enumerate() {
                h = Index::step(h, c);
                if path.as_bytes().get(i + 1).is_none_or(|&c| c == b'/') {
                    let k = h as usize & (n * 64 - 1);
                    f(k / 64, 1 << (k % 64));
                }
            }
        }
        let roads = self.roads.get_or_init(|| {
            let mut v = alloc::vec![0u64; self.len().next_power_of_two()];
            let n = v.len();
            for (i, m) in self.iter().enumerate() {
                each(m.fs(), m.root_path.trim_matches('/'), n, |w, b| v[w] |= b);
                if let Some(p) = self.upper(i) {
                    each(self[p].fs(), &self[p].place(&m.point), n, |w, b| v[w] |= b);
                }
            }
            v
        });
        !self.is_empty() && steps.iter().any(|s| {
            let mut hit = false;
            each(s.id.0, &s.from, roads.len(), |w, b| hit = roads[w] & b != 0);
            hit
        })
    }

    /// inode id のものがマウント先か (かもしれないなら true)
    fn may_cover(&self, id: (usize, u64)) -> bool {
        let v = self.seen();
        let (w, b) = Seen::bit(id);
        v.at[w] & b != 0
    }

    fn seen(&self) -> &Seen {
        self.seen.get_or_init(|| Seen::of(self))
    }

    /// 番号 id のもの
    fn by_id(&self, id: u32) -> Option<usize> {
        self.find(Index::id(id), |m| m.id == id)
    }

    /// i 番めの親
    fn upper(&self, i: usize) -> Option<usize> {
        let m = &self.all[i];
        if m.is_top() { None } else { self.by_id(m.parent) }
    }

    /// マウント parent の中の point (そのハッシュが h) にかぶせてあるもの
    fn child(&self, parent: u32, point: &str, h: u64) -> Option<usize> {
        self.find(Index::spot(h, parent), |m| m.parent == parent && !m.is_top() && *m.point == *point)
    }

    /// i 番めのマウントの rel にかぶせてあるもの (重ねたものは、いちばん上)
    fn cover(&self, i: usize, rel: &str) -> Option<usize> {
        let mut top = self.child(self.all[i].id, rel, Index::hash(rel))?;
        while let Some(k) = self.child(self.all[top].id, "", 0) {
            top = k;
        }
        Some(top)
    }

    /// どれが、i 番めか、その下のマウントか (何番めかで)
    fn tree(&self, i: usize) -> Vec<bool> {
        let mut inside = alloc::vec![false; self.all.len()];
        inside[i] = true;
        for k in i + 1..self.all.len() {
            inside[k] = self.upper(k).is_some_and(|p| inside[p]);
        }
        inside
    }

    /// path (先頭 / なし、見える名前) をふくむいちばん深いマウント。name なら path は名前 (そこにかぶせたものの中でなく、その名前の
    /// あるところ)。見るのは、いちばん長いマウント先の長さまでなので、マウントの数にも、path の深さにもよらない
    fn deepest(&self, path: &str, name: bool) -> usize {
        let b = path.as_bytes();
        if self.all.len() < 2 || name && b.is_empty() {
            return 0;
        }
        let v = self.seen();
        let (mut i, mut h) = (v.top, 0);
        for n in 1..=v.far.min(b.len()) {
            h = Index::step(h, b[n - 1]);
            let end = if n < b.len() { b[n] == b'/' } else { !name };
            if end && v.has(n) {
                i = v.find(h, |k| self.all[k].target.as_bytes() == &b[..n]).unwrap_or(i);
            }
        }
        i
    }
}

/// 名前で見えるマウント (かぶせたものの下にかくれていないもの) を、マウント先の名前 (target) から
#[derive(Clone)]
struct Seen {
    /// (名前のハッシュ, 何番め + 1)。0 はなし
    slots: Vec<(u32, u32)>,
    /// 根で見えるもの
    top: usize,
    /// いちばん長い名前の長さと、ある長さ (64 でわったあまりのビット)
    far: usize,
    lens: u64,
    /// マウント先の inode (かくれたものも) のビット
    at: [u64; 4],
}

impl Seen {
    fn of(l: &Table) -> Seen {
        let mut v = Seen { slots: alloc::vec![(0, 0); (l.len() * 2).next_power_of_two()], top: 0, far: 0, lens: 0, at: [0; 4] };
        let up: Vec<usize> = (0..l.len()).map(|i| l.upper(i).unwrap_or(i)).collect();
        // 根にかぶせたものがあるか、名前のハッシュ
        let (mut over, mut names) = (alloc::vec![false; l.len()], alloc::vec![None; l.len()]);
        for (i, m) in l.iter().enumerate() {
            over[up[i]] |= up[i] != i && m.point.is_empty();
            v.lens |= 1 << (m.target.len() % 64);
            let (w, b) = Seen::bit(m.at);
            v.at[w] |= b;
        }
        for (i, m) in l.iter().enumerate() {
            // 根から名前をたどって着くか (names が Some): 親に着いて、マウント先までの途中に、ほかのものがかぶさっていない。同じところに
            // 2 つはない (attach は、いちばん上のものの上に重ねる)
            let (p, point) = (up[i], m.point.as_bytes());
            names[i] = if p == i { (i == 0).then_some(0) } else { names[p] };
            let base = m.target.len() - point.len();
            if let Some(h) = &mut names[i]
                && !point.is_empty()
            {
                if base != 0 {
                    *h = Index::step(*h, b'/');
                }
                let mut open = !over[p];
                for (n, &c) in point.iter().enumerate() {
                    open &= c != b'/' || !v.has(base + n) || l.child(m.parent, &m.point[..n], Index::hash(&m.point[..n])).is_none();
                    *h = Index::step(*h, c);
                }
                if !open {
                    names[i] = None;
                }
            }
            if let Some(h) = names[i]
                && !over[i]
            {
                v.far = v.far.max(m.target.len());
                v.put(h, i);
                if m.target.is_empty() {
                    v.top = i;
                }
            }
        }
        v
    }

    fn bit(at: (usize, u64)) -> (usize, u64) {
        let k = Index::mix(ino_key(at)) & 0xff;
        (k as usize >> 6, 1 << (k & 63))
    }

    /// 長さ n の名前のものがあるかもしれないか
    fn has(&self, n: usize) -> bool {
        self.lens >> (n % 64) & 1 != 0
    }

    fn put(&mut self, h: u64, i: usize) {
        let mut s = self.slot(h);
        while self.slots[s].1 != 0 {
            s = (s + 1) & (self.slots.len() - 1);
        }
        self.slots[s] = (h as u32, i as u32 + 1);
    }

    fn slot(&self, h: u64) -> usize {
        h as usize & (self.slots.len() - 1)
    }

    fn find(&self, h: u64, hit: impl Fn(usize) -> bool) -> Option<usize> {
        let mut s = self.slot(h);
        while let Some(k) = (self.slots[s].1 as usize).checked_sub(1) {
            if self.slots[s].0 == h as u32 && hit(k) {
                return Some(k);
            }
            s = (s + 1) & (self.slots.len() - 1);
        }
        None
    }
}

/// 表の何番めかを引く索引。1 つのマウントを、いくつかの鍵 (kinds) から。slots は (鍵の下のほう, その鍵のもののあたま) で、同じ鍵のもの
/// (写した木では、同じ inode や名前がたくさん並ぶ) は next でつなぐ。値は 何番め * kinds + どの鍵か + 1 で、0 はなし。鍵が同じでもほかの
/// ものかもしれないので、引く人が中身をくらべる
#[derive(Clone)]
struct Index {
    slots: Vec<(u32, u32)>,
    next: Vec<u32>,
    kinds: usize,
}

/// Index と Seen のハッシュにかける数 (起動ごとにちがう奇数: init_mnt): 名前は、だれでも選べるので
static MIXER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

impl Index {
    // [lockless]
    fn mix(x: u64) -> u64 {
        let m = x as u128 * MIXER.load(core::sync::atomic::Ordering::Relaxed) as u128;
        m as u64 ^ (m >> 64) as u64
    }

    fn step(h: u64, b: u8) -> u64 {
        Index::mix(h ^ b as u64 ^ 0x80)
    }

    fn hash(s: &str) -> u64 {
        s.bytes().fold(0, Index::step)
    }

    fn key(h: u64, kind: u64) -> u64 {
        Index::mix(h ^ kind << 60)
    }

    fn id(id: u32) -> u64 {
        Index::key(id as u64, 1)
    }

    fn spot(h: u64, parent: u32) -> u64 {
        Index::key(h ^ (parent as u64) << 32, 2)
    }

    /// 親 parent (0 は、どれでも) の中の inode at
    fn at(at: (usize, u64), parent: u32) -> u64 {
        Index::key(ino_key(at) ^ (parent as u64).wrapping_mul(0x100_0000_01b3), 3)
    }

    fn name(fs: usize, name: &str) -> u64 {
        Index::key(Index::hash(name) ^ (fs as u64) << 48, 4)
    }

    fn of<const N: usize>(l: &[Rc<Mount>], keys: impl Fn(&Mount) -> [u64; N]) -> Index {
        let size = (l.len() * N * 3 / 2 + 1).next_power_of_two();
        let mut t = Index { slots: alloc::vec![(0, 0); size], next: alloc::vec![0; l.len() * N], kinds: N };
        for (i, m) in l.iter().enumerate() {
            for (k, key) in keys(m).into_iter().enumerate() {
                let (e, s) = (i * N + k, t.slot(key));
                t.next[e] = t.slots[s].1;
                t.slots[s] = (key as u32, e as u32 + 1);
            }
        }
        t
    }

    fn slot(&self, key: u64) -> usize {
        let mut s = key as usize & (self.slots.len() - 1);
        while self.slots[s].1 != 0 && self.slots[s].0 != key as u32 {
            s = (s + 1) & (self.slots.len() - 1);
        }
        s
    }

    fn find(&self, key: u64, mut hit: impl FnMut(usize) -> bool) -> Option<usize> {
        let mut e = self.slots[self.slot(key)].1;
        while let Some(k) = (e as usize).checked_sub(1) {
            if hit(k / self.kinds) {
                return Some(k / self.kinds);
            }
            e = self.next[k];
        }
        None
    }
}

pub struct MountNs {
    pub id: u64,
    /// 持ち主 (その中の root がマウントしてよい)
    pub own: crate::ns::Own,
    list: crate::cell::RefCell<Table>,
    /// 大きなロックなしの道が見るもの (None は INIT_VIEW)。list を変えたら mounts_changed
    view: Option<alloc::boxed::Box<View>>,
}

impl MountNs {
    // [lockless]
    fn view(&self) -> &View {
        self.view.as_deref().unwrap_or(&INIT_VIEW)
    }
}

/// なくなるとき、マウントは外したことに (Linux の put_mnt_ns の umount_tree): 開いたものを持つ人がまだいれば、のこる
impl Drop for MountNs {
    fn drop(&mut self) {
        DEAD.get().push(core::mem::take(&mut *self.list.borrow_mut()));
        SWEEP.store(true, core::sync::atomic::Ordering::Relaxed);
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
            MIXER.store(crate::rand::u64() | 1, core::sync::atomic::Ordering::Relaxed);
            Rc::new(MountNs {
                id: crate::ns::INIT_MNT,
                own: crate::ns::Own::INIT,
                list: Default::default(),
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

/// ns のマウントを、根のマウントから表の順に (mountinfo と同じもの。statmount と listmount)
pub fn mount_views(ns: &Rc<MountNs>) -> Vec<Rc<Mount>> {
    ns.list.borrow().all.clone()
}

/// ファイルシステム fs が読むだけか (Linux の SB_RDONLY: statmount の sb_flags)
pub fn sb_readonly(fs: usize) -> bool {
    sb_ro(fs)
}

/// いまの表を写した新しい namespace (unshare / clone の CLONE_NEWNS)。写したマウントは新しい番号 (Linux の copy_tree)。
/// 持ち主のユーザーの namespace がもとの表とちがうか、特権のない人 (no_new_privs) がはじめて作るなら、受けついだマウントは中では
/// 外せず、nodev、nosuid、noexec、読むだけ、atime も外せない (Linux の copy_mnt_ns の lock_mnt_tree)。empty なら根のマウントだけ
/// (UNSHARE_EMPTY_MNTNS)。その根は、いつも nullfs: Linux の起動のときの namespace の根は nullfs で、見えているルートはその上に
/// かぶさったもの。写した人の cwd と根は follow で
pub fn new_mnt_ns(id: u64, own: crate::ns::Own, empty: bool) -> Result<Rc<MountNs>, i64> {
    let from = current_mnt();
    if !empty {
        room(0, from.list.borrow().len())?;
    }
    let c = crate::cred::current();
    let lock = own.id() != from.own.id() || (c.ns.user.is_none() && !global_admin() && !from.own.lent(c));
    let mut list: Vec<Rc<Mount>> = Vec::new();
    let mut put = |mut m: Mount| {
        if lock {
            m.lock_attrs();
            m.fixed |= !m.is_top();
        }
        list.push(Rc::new(m));
    };
    if empty {
        // 起動のときの中のマウント (vfs_kern_mount) なので、relatime の印もない
        put(Mount::new(crate::nullfs::root(), "nullfs", "nullfs", false, ATTR_STRICTATIME));
    } else {
        // 根のマウントから番号をつける (Linux の copy_tree: 根がいちばん小さい。listmount は番号の順)
        let mut new = alloc::collections::BTreeMap::new();
        let all = from.list.borrow().all.clone();
        for (i, m) in all.iter().enumerate() {
            // たくさんあれば、写すあいだに大きなロックをゆずる。同時に写す人もいるので、数も見なおす
            if i % 256 == 255 {
                crate::proc::give_way();
                room(i, all.len() - i)?;
            }
            // マウントの namespace の口は写さない (loops: 新しい namespace は、どの口のものよりもあと)。それにかぶせたものも
            if !m.is_top() && (!new.contains_key(&m.parent) || crate::ns::mnt_ns_of(&m.root).is_some()) {
                continue;
            }
            let id = new_mnt_id();
            new.insert(m.id, id);
            put(Mount { id, parent: new.get(&m.parent).copied().unwrap_or(id), origin: m.id, _one: One::new(id), ..Mount::clone(m) });
        }
    }
    let view = alloc::boxed::Box::new(View::new());
    let list: Table = list.into();
    view.refresh(&list);
    let n = Rc::new(MountNs { id, own, list: crate::cell::RefCell::new(list), view: Some(view) });
    let all = ALL_MNT.get();
    all.retain(|w| w.strong_count() > 0);
    all.push(Rc::downgrade(&n));
    Ok(n)
}

/// 写した namespace ns に入る人の、もとの namespace のマウントにある cwd か根 s を、写したほうへ (Linux の copy_mnt_ns の new_fs)
pub fn follow(ns: &MountNs, s: &mut Spot) {
    if s.mnt() == 0 {
        return;
    }
    s.settle();
    if let Some(m) = ns.list.borrow().iter().find(|m| m.origin == s.mnt()) {
        s.onto(m.id, join_rel(&m.target, s.rel()), m.target.len(), ns.id);
    }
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
/// ブロック装置の上のもの (vfat、ntfs3、fuseblk) は、装置を開く許しを見ずに開くので、みな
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

/// 名前の版: マウントの表 (どの namespace のものも) を変えるたびと、ディレクトリか、だれかの使っているファイルの名前を変えるたびに進む。
/// 覚えている名前 (home::Spot) を、たしかめたときから変わっていないか
static MOUNTS_VER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// そのうち、マウントの表を変えたのは何度か
static TABLES_VER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// そのうち、ディレクトリの名前も、見えるものも、変わっていないのは、どの版からか: 開いたままのファイルの名前を変えるだけなら進まない
static DIRS_VER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

pub fn mounts_ver() -> u64 {
    MOUNTS_VER.load(core::sync::atomic::Ordering::Acquire)
}

// [lockless]
pub fn dirs_ver() -> u64 {
    DIRS_VER.load(core::sync::atomic::Ordering::Acquire)
}

/// 版を進める。dirs は、ディレクトリの名前か、マウントの表か
fn next_ver(dirs: bool) {
    use core::sync::atomic::Ordering::SeqCst;
    let v = MOUNTS_VER.fetch_add(1, SeqCst) + 1;
    if dirs {
        DIRS_VER.store_mb(v);
    }
}

/// ns のマウントの表 (かぶせたもの、読むだけなどの印) を変えたあと、表の借りを返してから: 大きなロックなしの道 (statc、
/// fastdir) に見せる写しを作りなおし、パスの覚えを古くして、いま前の表で ext4 を書きかえているものが終わるのを待つ (そちらは
/// ext4 のロックの中で、全体の版が引く前と同じかを見る: fastdir::still)。戻ったあとに、読むだけになったところへ書くものはない。
/// 表の版は、覚えを古くする前とあとに進める: 覚えを引く前とあとで表の版が同じなら、引いた答えは、その版の表のもの (statc::find)
fn mounts_changed(ns: &MountNs) {
    use core::sync::atomic::Ordering::SeqCst;
    ns.view().refresh(&ns.list.borrow());
    TABLES_VER.fetch_add(1, SeqCst);
    next_ver(true);
    names_changed();
    next_ver(true);
    drop(crate::smp::fs_lock());
}

/// ファイルシステムの根 fsroot を path (たどったあと) にかぶせる
pub fn mount_ro(path: &str, fsroot: InodeRef, source: &str, fstype: &str, ro: bool, attrs: u32) -> Result<(), i64> {
    check_mnt(path)?;
    let (target, dir) = lookup("", path, true)?;
    if dir.meta().is_dir() != fsroot.meta().is_dir() {
        return Err(-ENOTDIR);
    }
    // 同じファイルシステム (分けあうもの: cgroup2) を、それがかぶさっているところ (いちばん上のマウントの根) にもう一度は
    // EBUSY (16。Linux の do_add_mount の "Refuse the same filesystem on the same mount point")
    if at(&target, false, |l, i, rel| rel.is_empty() && !l[i].is_top() && l[i].fs() == fsroot.id().0) == Some(true) {
        return Err(-16);
    }
    let mut m = Mount::new(fsroot, source, fstype, ro, attrs);
    m.locked = not_revealing(&m)?;
    attach(alloc::vec![Rc::new(m)], &target, dir)
}

/// 新しくマウントする m (proc か sysfs: Inode::reveals) で、いまの namespace でかくしてあるものが見えてしまわないか (Linux の
/// mount_too_revealing)。よいのは、同じ種類の、外せないもの (Mount::fixed) が上にかぶさっていないマウントがもうあって、その外せない印より
/// ゆるくないとき。その外せない印を返す。でなければ EPERM。はじめの namespace の特権のある人は、いつでもよい
fn not_revealing(m: &Mount) -> Result<u32, i64> {
    let ns = current_mnt();
    if !m.root.reveals() || ns.own.id() == crate::ns::INIT_USER && global_admin() {
        return Ok(0);
    }
    let l = ns.list.borrow();
    // (マウントするためだけの、いつも空のディレクトリ (sysfs の 0555: /sys/fs/cgroup など) にかぶせたものは、何もかくしていない。いま空な
    // だけのものは、あとで中身ができる)
    let empty = |d: &InodeRef| **m.fstype == *"sysfs" && d.meta().mode & 0o777 == 0o555 && d.readdir().is_ok_and(|v| v.is_empty());
    let covers = |c: &Mount| c.fixed && !c.on.as_ref().is_some_and(empty);
    l.iter()
        .filter(|o| **o.fstype == **m.fstype && o.root_path.trim_matches('/').is_empty())
        .filter(|o| m.ro || o.locked & ATTR_RDONLY == 0 && !sb_ro(o.fs()))
        .filter(|o| o.locked & ATTR_ATIME == 0 || (o.attrs ^ m.attrs) & ATTR_ATIME == 0)
        .find(|o| !l.iter().any(|c| c.parent == o.id && c.id != o.id && covers(c)))
        .map(|o| o.locked & (ATTR_RDONLY | ATTR_ATIME))
        .ok_or(-crate::cred::EPERM)
}

/// bind マウント (MS_BIND): src (先頭 / なし、たどったあと) の root (ディレクトリかファイル。path も同じ種類) を path に。mountinfo の root の欄と、
/// もと・種類は、src をふくむマウントのもの (Linux と同じ。前の aios は もと が "/src"、種類が "none" だった)
/// recursive (MS_REC) なら、src の下のマウントも写して、path の下の同じところへ (写すのは置く前: path が src の下でも、置いたものは
/// 写さない)
pub fn mount_bind(path: &str, root: InodeRef, src: &str, ro: bool, attrs: u32, recursive: bool) -> Result<(), i64> {
    may_copy(src, &root)?;
    check_mnt(path)?;
    let mut v = copy_tree(src, root, recursive)?;
    if v.iter().any(|m| loops(m)) {
        return Err(crate::why::inval());
    }
    let top = Rc::make_mut(&mut v[0]);
    top.ro |= ro;
    top.attrs |= attrs;
    note_attrs(top.attrs, &top.root);
    let (target, dir) = lookup("", path, true)?;
    attach(v, &target, dir)
}

/// m が、いまの namespace か、それより前に作られたマウントの namespace の口 (/proc/PID/ns/mnt) か (Linux の mnt_ns_loop)。置けるのは
/// あとのものだけ: でないと、namespace どうしが持ちあって輪になり、だれも使わなくなっても、中のマウントごと消えない
fn loops(m: &Mount) -> bool {
    use crate::ns::{mnt_ns_of, ns_id};
    mnt_ns_of(&m.root).is_some_and(|n| ns_id(n.id) <= ns_id(current_mnt().id))
}

/// 写せるもとか (Linux の may_copy_tree): いまの namespace のものか、はなれたマウントか、nsfs の口
fn may_copy(src: &str, root: &InodeRef) -> Result<(), i64> {
    if detached_id(src).is_some() || crate::ns::bare(root, src).is_some() { Ok(()) } else { check_mnt(src) }
}

/// src (たどったあと。そこの inode は root) から下の写し (Linux の copy_tree と clone_mnt): 印と、外せない印は、もとのマウントのものを
/// 受けつぐ。recursive なら、その下にかぶせたものも。でなければ、外せないものが下にかぶさっていれば EINVAL (has_locked_children:
/// その下にかくれているものが、写しでは見えてしまう)
fn copy_tree(src: &str, root: InodeRef, recursive: bool) -> Result<Vec<Rc<Mount>>, i64> {
    if let Some(name) = crate::ns::bare(&root, src) {
        // どこにもマウントしていない nsfs (Linux のカーネルの中のマウント: 印はない) から
        room(0, 1)?;
        let mut m = Mount::new(root, "nsfs", "nsfs", false, ATTR_STRICTATIME);
        m.root_path = Rc::new(name.into());
        return Ok(alloc::vec![Rc::new(m)]);
    }
    // 表の並びだけを先に写す (マウントは分けあう): たくさんあれば、作るあいだに大きなロックをゆずるので
    let (all, rel) = at(src, false, |l, i, rel| {
        let below_it = |m: &Mount| !m.is_top() && m.parent == l[i].id && under(&m.point, rel);
        if !recursive && l.iter().any(|m| m.fixed && below_it(m)) {
            return Err(crate::why::inval());
        }
        Ok((l[i..if recursive { l.len() } else { i + 1 }].to_vec(), String::from(rel)))
    })
    .ok_or_else(crate::why::inval)??;
    let (from, rel) = (&all[0], &*rel);
    // 写すもの: 何番めか、その親は写しの何番めか。はじめに、もとの番号から写しの何番めか
    let (mut new, mut pick) = (alloc::collections::BTreeMap::from([(from.id, 0)]), Vec::new());
    for (k, m) in all.iter().enumerate().skip(1) {
        now_and_then(k);
        if let Some(&p) = new.get(&m.parent).filter(|&&p| !m.is_top() && (p != 0 || under(&m.point, rel))) {
            pick.push((k, p));
            new.insert(m.id, pick.len());
        }
    }
    room(0, 1 + pick.len())?;
    let rp = &from.root_path;
    let root_path = if rel.is_empty() { rp.clone() } else { Rc::new(alloc::format!("{}/{}", rp.trim_end_matches('/'), rel).into()) };
    home::may_hold(&root_path, 1)?;
    let id = new_mnt_id();
    let mut top = Mount { id, root, root_path, _one: One::new(id), ..Mount::clone(from) };
    top.detach();
    let mut v = alloc::vec![Rc::new(top)];
    for (n, (k, p)) in pick.into_iter().enumerate() {
        now_and_then(n);
        let (m, up) = (&all[k], &v[p]);
        let point = if p == 0 { below(&m.point, rel) } else { &m.point };
        let id = new_mnt_id();
        v.push(Rc::new(Mount { id, parent: up.id, point: String::from(point).into(), target: join_rel(&up.target, point).into(), _one: One::new(id), ..Mount::clone(m) }));
    }
    Ok(v)
}

/// たくさんのマウントを見て回る n 回めに: 256 こごとに、大きなロックをゆずる。表は借りずに呼ぶ
fn now_and_then(n: usize) {
    if n % 256 == 255 {
        crate::proc::give_way();
    }
}

/// 木 v を、いまの namespace の to (たどったあと。そこの inode は dir) にかぶせる。知らせは上から
fn attach(mut v: Vec<Rc<Mount>>, to: &str, mut dir: InodeRef) -> Result<(), i64> {
    let ns = current_mnt();
    let ids: Vec<u32> = v.iter().map(|m| m.id).collect();
    // 見える名前を、前の base の下のものから、base の下のものに
    let rename = |m: &mut Rc<Mount>, was: &str, base: &str| {
        let target = join_rel(base, below(&m.target, was)).into();
        Rc::make_mut(m).target = target;
    };
    let mut was = String::new();
    if v.len() > 256 {
        // たくさんあれば、名前を先に、大きなロックをゆずりながら。そのあいだに変わったかもしれないので、もう 1 度たどる
        {
            let l = ns.list.borrow();
            room(l.len(), v.len())?;
            let (p, point, _) = landing(&l, to, dir)?;
            was = join_rel(&l[p].target, &point);
        }
        home::may_hold(&was, v.len())?;
        for (n, m) in v.iter_mut().enumerate() {
            now_and_then(n);
            rename(m, "", &was);
        }
        dir = lookup("", to, true)?.1;
    }
    {
        let mut l = ns.list.borrow_mut();
        room(l.len(), v.len())?;
        let (p, point, dir) = landing(&l, to, dir)?;
        let base = join_rel(&l[p].target, &point);
        if base != was {
            home::may_hold(&base, v.len())?;
            v.iter_mut().for_each(|m| rename(m, &was, &base));
        }
        let top = Rc::make_mut(&mut v[0]);
        (top.parent, top.point, top.at, top.on) = (l[p].id, point.into(), dir.id(), Some(dir));
        l.append(&mut v);
    }
    mounts_changed(&ns);
    for (n, id) in ids.into_iter().enumerate() {
        now_and_then(n);
        mnt_note(&ns, id, notify::FS_MNT_ATTACH);
    }
    Ok(())
}

/// to (たどったあと。そこの inode は dir) にかぶせるところ: (親のマウント, その中のマウント先, その inode)。見えないところに、もう
/// かぶさっているものがあれば、そのいちばん上に (Linux の lock_mount)
fn landing(l: &Table, to: &str, dir: InodeRef) -> Result<(usize, String, InodeRef), i64> {
    let (i, rel) = locate(l, to, false).ok_or_else(crate::why::inval)?;
    Ok(match l.cover(i, rel) {
        Some(k) => (k, String::new(), l[k].root.clone()),
        None => (i, rel.into(), dir),
    })
}

/// path が t の下 (t そのものも)。t が "" (ルート) ならどれも
fn under(path: &str, t: &str) -> bool {
    t.is_empty() || path == t || (path.len() > t.len() && path.starts_with(t) && path.as_bytes()[t.len()] == b'/')
}

/// つなぎかえたあとに: 親が子より前にくるようにならべ (同じ深さは前の順のまま)、target を作りなおす
fn settle(l: &mut Table) {
    // 深さ (1 から。0 は、まだわからない)
    let mut deep = alloc::vec![0u32; l.len()];
    for i in 0..l.len() {
        let (mut k, mut path) = (i, Vec::new());
        while deep[k] == 0 {
            match l.upper(k) {
                Some(p) => {
                    path.push(k);
                    k = p;
                }
                None => deep[k] = 1,
            }
        }
        for c in path.into_iter().rev() {
            deep[c] = deep[k] + 1;
            k = c;
        }
    }
    if !deep.is_sorted() {
        let mut v: Vec<(u32, Rc<Mount>)> = deep.into_iter().zip(core::mem::take(&mut **l)).collect();
        v.sort_by_key(|x| x.0);
        **l = v.into_iter().map(|x| x.1).collect();
    }
    for i in 0..l.len() {
        let (p, m) = (l.upper(i).map_or("", |p| &*l[p].target), &l[i]);
        // 変わらないものは写さない。target は Index にはないので、捨てるのは Seen だけ
        let same = if p.is_empty() || m.point.is_empty() { m.target.len() == p.len() + m.point.len() } else { m.target.len() == p.len() + 1 + m.point.len() } && m.target.starts_with(p) && m.target.ends_with(&*m.point);
        if !same {
            let target = join_rel(p, &m.point).into();
            Rc::make_mut(&mut l.all[i]).target = target;
            l.seen.take();
        }
    }
}

/// 印つきの path の、l の中のマウントと、その根からのパス。l にないものなら None
fn marked<'a>(l: &Table, path: &'a str) -> Option<(usize, &'a str)> {
    let (id, rel) = home::split(path)?;
    Some((l.by_id(id)?, rel))
}

/// path (たどったあと。印つきでも) の、l の中のマウントと、その根からのパス。l にないものなら None
fn locate<'a>(l: &Table, path: &'a str, name: bool) -> Option<(usize, &'a str)> {
    if path.starts_with('\0') {
        return marked(l, path);
    }
    let path = path.trim_start_matches('/');
    let i = l.deepest(path, name);
    Some((i, below(path, &l.get(i)?.target)))
}

/// path (たどったあと) のあるマウントの表 (いまの namespace のもの。印つきなら、はなれたマウントの木か、ほかの namespace のものか、
/// 外したものかも) で f を: (表, その中の番号, マウントの根からのパス)。どこにもなければ None
fn at<T>(path: &str, name: bool, f: impl FnOnce(&Table, usize, &str) -> T) -> Option<T> {
    let ns = current_mnt();
    let l = ns.list.borrow();
    if let Some((i, rel)) = locate(&l, path, name) {
        return Some(f(&l, i, rel));
    }
    if let Some((l, (i, rel))) = apart().find_map(|l| Some((l, marked(l, path)?))) {
        return Some(f(l, i, rel));
    }
    let ns = all_tables().into_iter().find(|n| marked(&n.list.borrow(), path).is_some())?;
    let l = ns.list.borrow();
    marked(&l, path).map(|(i, rel)| f(&l, i, rel))
}

/// マウント mnt の rel を、いまのプロセスの文字で (その名前で見えなければ印つき)
pub fn name_of(mnt: u32, rel: &str) -> String {
    let ns = current_mnt();
    let l = ns.list.borrow();
    if let Some(i) = l.by_id(mnt) {
        let path = join_rel(&l[i].target, rel);
        if l.deepest(&path, false) == i {
            return path;
        }
    }
    home::mark(mnt, rel)
}

/// いまのプロセスに、名前 path (はじめの base がマウント先) で、マウント mnt のものが見えるか
pub fn shows(mnt: u32, path: &str, base: usize) -> bool {
    let ns = current_mnt();
    let l = ns.list.borrow();
    l.get(l.deepest(path, false)).is_some_and(|m| m.id == mnt && m.target.len() == base)
}

/// 開いたもののところ (Spot::new): path は、いまのプロセスの文字で、たどったあと
pub fn spot(path: String) -> Spot {
    let ver = mounts_ver();
    let path = if path.starts_with('/') { path.trim_start_matches('/').into() } else { path };
    if let Some((id, rel)) = home::split(&path) {
        if id == 0 {
            return Spot::nowhere(rel.into());
        }
        let base = at(&path, false, |l, i, _| l[i].target.clone()).unwrap_or_default();
        let ns = all_tables().iter().find(|n| n.list.borrow().by_id(id).is_some()).map_or(0, |n| n.id);
        return Spot::from_parts(join_rel(&base, rel), id, base.len(), ns);
    }
    let Some((id, base, root)) = at(&path, false, |l, i, rel| (l[i].id, l[i].target.len(), rel.is_empty().then(|| l[i].root.id()))) else { return Spot::nowhere(path) };
    let mut s = Spot::seen_at(path, id, base, crate::proc::mnt_id(), ver);
    if let Some(id) = root {
        s.mine(id);
    }
    s
}

/// マウントの namespace ns の人の文字 path (たどったあと) を、いまのプロセスの文字に
pub fn from_ns(ns: &Option<Rc<MountNs>>, path: &str) -> String {
    let ns = ns.clone().unwrap_or_else(init_mnt);
    let l = ns.list.borrow();
    match locate(&l, path, false) {
        Some((i, rel)) => name_of(l[i].id, rel),
        None => path.into(),
    }
}

/// path (たどったあと) の、マウントの木の根からの名前: 印つきでも、そのまわりのマウントをのぼった名前に (Linux の d_path)
pub fn full(path: &str) -> String {
    if !path.starts_with('\0') {
        return path.into();
    }
    at(path, false, |l, i, rel| join_rel(&l[i].target, rel)).unwrap_or_else(|| home::plain(path).into())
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

/// inode の番号 (ファイルシステム, その中の番号) を 1 つの数に
// [lockless]
pub fn ino_key(id: (usize, u64)) -> u64 {
    id.1 | (id.0 as u64) << 48
}

/// inode の番号 (ino_key) の hash (上のほうのビットを使う)。となりどうしのファイルシステムの、となりどうしの番号も散らばる
// [lockless]
pub fn ino_hash(key: u64) -> u64 {
    Index::mix(key)
}

impl View {
    const fn new() -> View {
        use core::sync::atomic::{AtomicBool, AtomicU64};
        View { seq: AtomicU64::new(0), at: [const { AtomicU64::new(0) }; 64], many: AtomicBool::new(false) }
    }

    /// 表 l に合わせる (大きなロックの中で)
    fn refresh(&self, l: &Table) {
        use core::sync::atomic::Ordering::{Release, SeqCst};
        self.seq.fetch_add(1, SeqCst);
        self.many.store(l.len() > self.at.len(), Release);
        for (i, slot) in self.at.iter().enumerate() {
            slot.store(l.get(i).map_or(0, |m| ino_key(m.at)), Release);
        }
        self.seq.fetch_add(1, SeqCst);
    }

    /// id のものがマウント先か (かもしれないなら true)
    // [lockless]
    fn has(&self, id: (usize, u64)) -> bool {
        use core::sync::atomic::Ordering::SeqCst;
        let (seq, k) = (self.seq.load(SeqCst), ino_key(id));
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

/// path (先頭 / なし、たどったあと) のあるマウントを 1 語に (statc の表、Spot::fast): 番号 (WORD_ID) と、マウント先の長さ
/// (WORD_BASE から WORD_LEN ビット)、WORD_RO、WORD_ROOT。わからなければ (名前で見えないものと、入りきらない長さ) 0
pub fn mount_word(path: &str) -> u64 {
    if path.starts_with('\0') {
        return 0;
    }
    at(path, false, |l, i, rel| {
        let m = &l[i];
        if m.target.len() >> WORD_LEN != 0 {
            return 0;
        }
        m.id as u64 | (m.target.len() as u64) << WORD_BASE | if m.ro || sb_ro(m.fs()) { WORD_RO } else { 0 } | if rel.is_empty() { WORD_ROOT } else { 0 }
    })
    .unwrap_or(0)
}

pub const WORD_ID: u64 = 0xffff_ffff;
pub const WORD_BASE: u32 = 32;
pub const WORD_LEN: u32 = 24;
/// 書けない (マウントかファイルシステムが読むだけ: check_writable が EROFS)
pub const WORD_RO: u64 = 1 << 62;
/// マウントの根
pub const WORD_ROOT: u64 = 1 << 63;

/// path がマウントの根か (umount できるか: Linux の can_umount の path_mounted)
pub fn mounted(path: &str) -> bool {
    at(path, false, |_, _, rel| rel.is_empty()).unwrap_or(false)
}

/// path にかぶせてあるもの (いちばん上) の印を attrs (ATTR_RDONLY も) に (mount -o remount,ro。Linux の do_reconfigure_mnt と
/// do_remount の set_mount_attributes: 前の印は残らない)。keep_atime なら atime のしかたは前のまま。sb なら
/// ファイルシステムも読むだけに / 書けるように (Linux の順: 印を外せるか、ファイルシステム、それからマウントの印)
pub fn remount(path: &str, attrs: u32, keep_atime: bool, sb: bool, data: &str) -> Result<(), i64> {
    let ns = current_mnt();
    let ro = attrs & ATTR_RDONLY != 0;
    let id = locate(&ns.list.borrow(), path, false).filter(|(_, rel)| rel.is_empty()).map(|(i, _)| ns.list.borrow()[i].id).ok_or_else(crate::why::inval)?;
    let want = |m: &Mount| attrs | if keep_atime { m.attrs & (ATTR_ATIME | ATTR_NODIRATIME) } else { 0 };
    let with = |f: &mut dyn FnMut(&mut Mount) -> Result<InodeRef, i64>| -> Result<InodeRef, i64> {
        let mut l = ns.list.borrow_mut();
        // 書き出しを待つあいだに、外したかもしれない
        let i = l.by_id(id).ok_or_else(crate::why::inval)?;
        f(l.edit(i))
    };
    let root = with(&mut |m| {
        if sb && !may_change_sb(m.fs()) {
            return Err(-crate::cred::EPERM);
        }
        m.clone().set_attrs(want(m)).map(|_| m.root.clone())
    })?;
    if sb {
        if !data.is_empty() {
            root.reconfigure(data)?;
        }
        remount_sb(&root, ro)?;
    }
    with(&mut |m| m.set_attrs(want(m)).map(|_| m.root.clone()))?;
    mounts_changed(&ns);
    Ok(())
}

/// root のファイルシステムを、読むだけに / 書けるように (Linux の reconfigure_super)。読むだけにするのは、書ける口で開いた
/// ファイルと、消したのにまだ開いているファイルがあれば EBUSY (sb_prepare_remount_readonly)。みな書いて、きれいに止める
pub fn remount_sb(root: &InodeRef, ro: bool) -> Result<(), i64> {
    const EBUSY: i64 = 16;
    let fs = root.id().0;
    if !ro {
        root.may_write()?;
    }
    let ro = ro || root.always_ro();
    if ro && !sb_ro(fs) {
        shed_later(|_| true, u64::MAX);
        if in_use_to_write(fs) {
            return Err(-EBUSY);
        }
        // 眠って待てるものを先に。そのあいだに開いたものがないか、もう一度見る
        let _ = sync_one_wait(root, None);
        // 数えてから印を立てるまで、新しく開かせない
        let _quiet = crate::file::Quiet::new();
        if in_use_to_write(fs) {
            return Err(-EBUSY);
        }
        set_sb_ro(fs, true);
        crate::proc::flush_sleepable(|| root.settle());
    } else {
        set_sb_ro(fs, ro);
        if !ro {
            root.seal(false);
        }
    }
    Ok(())
}

/// ディスクのファイルシステムをみな、使っている人がいても、書き出してから読むだけに (SysRq の u: Linux の do_emergency_remount)。
/// あたらしいものから
pub fn emergency_remount() {
    for r in newest_first() {
        let fs = r.id().0;
        if !sb_ro(fs) {
            let _ = sync_one_wait(&r, None);
            if r.seal(true) {
                set_sb_ro(fs, true);
            }
        }
    }
}

/// ファイルシステム fs に、書ける口で開いたもの (Linux の mnt_get_writers) か、消したのにまだ開いているもの (s_remove_count) が
/// あるか。写したもの (mmap) は、開いたものをもっている。もっていなければ (大きなロックなしの mmap)、書ける共有の写しだけ
fn in_use_to_write(fs: usize) -> bool {
    let (mut writes, mut open) = (false, Vec::new());
    let mut see = |of: &crate::file::OpenFile| {
        if let Some((ino, _)) = of.node().filter(|n| n.0.id().0 == fs) {
            writes |= of.writable();
            open.push(ino.clone());
        }
    };
    crate::proc::each_open_file(&mut see);
    crate::file::each_kept(&mut |f| _ = f.try_borrow().map(|of| see(&of)));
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

/// どこにもつながらないもの (口を閉じて捨てた、はなれたマウントなど) の印: なにもわからないので、いちばんきびしく
const LOST: (bool, u32) = (true, ATTR_NOSUID | ATTR_NODEV | ATTR_NOEXEC);

/// どのマウントの表にもない path の印: カーネルの中だけのもの (memfd など: 0 番) には、なにもない
fn unseen(path: &str) -> (bool, u32) {
    if home::split(path).is_some_and(|s| s.0 == 0) { (false, 0) } else { LOST }
}

/// path (先頭 / なし、たどったあとのもの) に書いてよいか: そのマウントかファイルシステムが読むだけなら EROFS
pub fn check_writable(path: &str) -> Result<(), i64> {
    const EROFS: i64 = 30;
    if at(path, false, |l, i, _| l[i].ro || sb_ro(l[i].fs())).unwrap_or_else(|| unseen(path).0) { Err(-EROFS) } else { Ok(()) }
}

/// いまの namespace のマウントのパスか (Linux の check_mnt)。ほかの namespace のものは、動かすことも、写すことも、印を変えることも
/// できない (EINVAL)
pub fn check_mnt(path: &str) -> Result<(), i64> {
    if locate(&current_mnt().list.borrow(), path, false).is_some() { Ok(()) } else { Err(crate::why::inval()) }
}

/// Inode::marks の印: strictatime でマウントしたことがある (file_accessed は覚え (statc::atime_fresh) を使わず、毎回マウントを
/// 見る。覚えは inode ごとで、どのマウントから読んだかを持たないので)
pub const MARK_STRICT: u8 = 1;
/// noexec でマウントしたことがある (実行できるように写すのは、マウントを見るふつうの道で: vm::fast_mmap_file)
pub const MARK_NOEXEC: u8 = 2;
/// 印を持たないファイルシステムのどれかを、strictatime でマウントしたことがあるか
static STRICT_ANY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn note_attrs(attrs: u32, root: &InodeRef) {
    use core::sync::atomic::Ordering::Relaxed;
    let strict = attrs & ATTR_ATIME == ATTR_STRICTATIME;
    match root.marks() {
        Some(m) => {
            m.fetch_or(strict as u8 * MARK_STRICT | (attrs & ATTR_NOEXEC != 0) as u8 * MARK_NOEXEC, Relaxed);
        }
        None => {
            STRICT_ANY.fetch_or(strict, Relaxed);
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

/// ino のファイルシステムに、strictatime のマウントがあったか (なければ、relatime の決まりで変えなくてよいものは、マウントを見ずにすむ)
// [lockless]
fn strict_seen(ino: &InodeRef) -> bool {
    use core::sync::atomic::Ordering::Relaxed;
    ino.marks().map_or_else(|| STRICT_ANY.load(Relaxed), |m| m.load(Relaxed) & MARK_STRICT != 0)
}

/// 大きなロックなしの read と getdents: 読んでも atime を変えなくてよいか (O_NOATIME で開いた、atime を持たない、
/// file_accessed が覚えた「変えなくてよい」がいまも正しい、覚えになければ inode の時刻 (peek_meta) が relatime の決まりで
/// 変えなくてよい: それを覚える)。わからなければふつうの道へ (そこで file_accessed)
// [lockless]
pub fn atime_fresh(ino: &InodeRef, flags: u32) -> bool {
    let gran = ino.atime_gran();
    if flags & O_NOATIME != 0 || gran == 0 {
        return true;
    }
    if strict_seen(ino) {
        return false;
    }
    let now = crate::timer::coarse_epoch_ns();
    let now = now - now % gran;
    let id = ino.id();
    if crate::statc::atime_fresh(id, now / SEC) {
        return true;
    }
    let ver = crate::statc::ino_ver(id);
    match ino.peek_meta().and_then(|m| relatime_until(&m, now)) {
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
    // ext4 と tmpfs は、書くときの時刻と同じ粗い時計で (Linux の touch_atime の current_time): 書いてすぐ読んでも、同じ tick の中なら
    // 変えない
    let now = if gran >= SEC || ino.page_cacheable() || ino.fast_stat() { crate::timer::coarse_epoch_ns() } else { crate::timer::stamp_ns() };
    let now = now - now % gran;
    let id = ino.id();
    let strict_seen = strict_seen(ino);
    let cached = ino.page_cacheable() && !strict_seen;
    if cached && crate::statc::atime_fresh(id, now / SEC) {
        return;
    }
    let ver = crate::statc::ino_ver(id);
    let m = if ino.page_cacheable() { None } else { ino.peek_meta() }.unwrap_or_else(|| ino.meta());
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
    ino.ready(Soon::Xattr(false));
    // chattr +A (FS_NOATIME_FL): 印を変えれば inode を書くので、覚えはそのとき古くなる
    if ino.fs_flags().is_ok_and(|f| f & 0x80 != 0) {
        learn(u64::MAX);
        return;
    }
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
    at(path, false, |l, i, _| if l[i].fs() == fs { (l[i].ro, l[i].attrs) } else { (false, 0) }).unwrap_or_else(|| unseen(path))
}

/// path (たどったあと) のあるマウントの印 (ATTR_NOEXEC など: exec、mmap、デバイスを開くときに見る)
pub fn mount_flags(path: &str) -> u32 {
    at(path, false, |l, i, _| l[i].attrs).unwrap_or_else(|| unseen(path).1)
}

/// path (たどったあと) のあるマウントの印を statfs の f_flags に (Linux の calculate_f_flags: マウントのものと、ファイルシステムの
/// 読むだけ)。コンテナの道具は、ここで見た印をつけて、マウントしなおす
pub fn mount_st(path: &str) -> u64 {
    const ST: [(u32, u64); 5] = [(ATTR_NOSUID, 0x2), (ATTR_NODEV, 0x4), (ATTR_NOEXEC, 0x8), (ATTR_NODIRATIME, 0x800), (ATTR_NOSYMFOLLOW, 0x2000)];
    let (ro, attrs) = at(path, false, |l, i, _| (l[i].ro || sb_ro(l[i].fs()), l[i].attrs)).unwrap_or_else(|| unseen(path));
    let atime = match attrs & ATTR_ATIME {
        ATTR_NOATIME => 0x400,
        ATTR_STRICTATIME => 0,
        _ => 0x1000,
    };
    ST.iter().filter(|(a, _)| attrs & a != 0).fold(ST_VALID | ro as u64 | atime, |f, (_, st)| f | st)
}

/// f_flags があるという印 (f_flags を知らない古いカーネルは 0)
pub const ST_VALID: u64 = 0x20;

pub const MNT_FORCE: u64 = 1;
pub const MNT_DETACH: u64 = 2;
pub const MNT_EXPIRE: u64 = 4;

/// MNT_EXPIRE の印をつけたマウントの番号 (Linux の mnt_expiry_mark)
static EXPIRING: crate::spinlock::SpinLock<Vec<u32>> = crate::spinlock::SpinLock::new(Vec::new());

/// マウント id を使っている人 (開いたもの、写したもの、動かしているプログラム、cwd、根、送っている途中のもの、loop のもと、スワップ) がいるか
/// (Linux の mnt_count)。閉じたファイルの棚 (file::Shelf) のものは、使っていない。/dev/null などの装置と bind したソケットは、aios では
/// パスを持たないので数えない (名前つきのパイプは数える: node)
fn in_use(id: u32) -> bool {
    crate::mntuse::used(id) && {
        crate::file::shelf_flush_all();
        crate::mntuse::used(id)
    }
}

/// path (たどったあと) に、あとからかぶせたものがあれば、そのいちばん上の根 (Linux の LOOKUP_MOUNTPOINT の handle_lookup_down):
/// pivot_root(".", ".") のあとの umount2(".") が、cwd の上に重なったもとの根を外す
pub fn topmost(path: String) -> String {
    match at(&path, false, |l, i, rel| l.cover(i, rel).map(|k| l[k].id)).flatten() {
        Some(k) => name_of(k, ""),
        None => path,
    }
}

/// umount2 (Linux の do_umount): path (たどったあと) が、いまの namespace のマウントの根でなければ EINVAL (ルートも。外から
/// 受けついだもの (Mount::fixed) も)。MNT_EXPIRE は DETACH か FORCE といっしょ、または root (chroot の根) のマウントなら EINVAL、
/// 使っていれば EBUSY、印がなければ印をつけて EAGAIN、あれば外す。MNT_DETACH は使っていても下のマウントごと外す。ほかは、下に
/// マウントがあるか、使っている人がいれば (in_use) EBUSY。MNT_FORCE は、外せるかを見る前にファイルシステムに知らせる (Linux の
/// umount_begin: Inode::umount_begin。FUSE はつながりを切る。tmpfs と ext4 は何もしない)。
/// ないもの: Linux はマウントを通ってたどるたび (mntput) に MNT_EXPIRE の印を消すが、aios は消さない (2 回目はいつも外す)
pub fn umount(path: &str, flags: u64) -> Result<(), i64> {
    const EBUSY: i64 = 16;
    const EAGAIN: i64 = 11;
    let detach = flags & MNT_DETACH != 0;
    let ns = current_mnt();
    // 消したファイルの片づけがのこっていれば、先に (外したあとのディスクに、途中のものを残さない)
    shed_later(|_| true, u64::MAX);
    // 使っている人を数えてから表を変えるまで、新しく開かせない
    let quiet = crate::file::Quiet::new();
    let gone = {
        let mut l = ns.list.borrow_mut();
        let i = locate(&l, path, false).filter(|&(i, rel)| rel.is_empty() && !l[i].is_top() && !l[i].fixed).ok_or_else(crate::why::inval)?.0;
        let id = l[i].id;
        drop(l);
        let busy = || ns.list.borrow().iter().any(|m| m.parent == id) || in_use(id);
        if flags & MNT_EXPIRE != 0 {
            let root = crate::proc::current_root();
            if flags & (MNT_FORCE | MNT_DETACH) != 0 || mount_of(&root).0 == id as u64 {
                return Err(crate::why::inval());
            }
            if busy() {
                return Err(-EBUSY);
            }
            let mut marks = EXPIRING.lock();
            if !marks.contains(&id) {
                marks.push(id);
                return Err(-EAGAIN);
            }
        }
        if flags & MNT_FORCE != 0 {
            let root = ns.list.borrow()[i].root.clone();
            root.umount_begin();
        }
        if !detach && busy() {
            return Err(-EBUSY);
        }
        l = ns.list.borrow_mut();
        // umount_begin が眠ったあいだに、ほかの人が外したかもしれない
        let i = l.by_id(id).ok_or_else(crate::why::inval)?;
        take_tree(&mut l, i)
    };
    dropped(&ns, gone, false);
    drop(quiet);
    Ok(())
}

/// l の i 番めを、その下のマウントごと外す (上から)
fn take_tree(l: &mut Table, i: usize) -> Table {
    let mut inside = l.tree(i).into_iter();
    let (gone, kept): (Vec<_>, Vec<_>) = core::mem::take(&mut **l).into_iter().partition(|_| inside.next() == Some(true));
    **l = kept;
    gone.into()
}

/// ns の表から外したもの (表の借りは返してから): 後片づけと、知らせ。大きなロックをゆずるのは、表も、ロックなしの道が見るもの
/// (View) も、使っている人の名前も、みなそろえたあと
fn dropped(ns: &MountNs, gone: Table, connected: bool) {
    EXPIRING.lock().retain(|&m| gone.by_id(m).is_none());
    let ids: Vec<u32> = gone.iter().map(|m| m.id).collect();
    let covered = !connected && gone[0].target.is_empty();
    mounts_changed(ns);
    // 閉じたファイルの棚 (file::Shelf) に、外したものの inode が残らないように
    crate::file::shelf_flush_all();
    if connected || covered {
        shed(gone, connected);
    } else {
        DEAD.get().push(gone);
        SWEEP.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    if covered {
        // 根にかぶせていたものを外して、かくれていた根がまた見えた (pivot_root(".", ".") のあと): 「いまの根」(Spot::root) に
        let top = ns.list.borrow().first().map_or(0, |m| m.id);
        if mount_of("").0 == top as u64 {
            crate::proc::reseat(&|who, s| (who == ns.id && s.mnt() == top && s.rel().is_empty()).then(Spot::root));
        }
    }
    tidy();
    for (n, id) in ids.into_iter().enumerate() {
        now_and_then(n);
        mnt_note(ns, id, notify::FS_MNT_DETACH);
    }
}

// ---- 外したあとも使われているマウント ----
// 開いたもの、cwd、根は、外したマウント (umount の MNT_DETACH、なくなった namespace、口を閉じたはなれたマウント) のものでも、その印
// (読むだけなど) のまま使える (Linux の struct path が持つ mount)。最後の 1 つがなくなったら片づける

/// 外したもの。親は、いっしょに外してつながったままのもの
static LIMBO: Bkl<Table> = Bkl::new(Table::EMPTY);
/// 外した木と、なくなった namespace の表: つぎの sweep で、だれか使っていれば LIMBO に、いなければ (ふつうは) そのまますてる
static DEAD: Bkl<Vec<Table>> = Bkl::new(Vec::new());
/// 外したマウントと、はなれたマウントの番号のめじるし (番号 % 64 のビット): そのどれかのものを手放したら、SWEEP を立てる
static LOOSE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SWEEP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// マウント mnt のもの (Spot) を手放した
// [lockless]
pub fn let_go(mnt: u32) {
    if adrift(mnt) {
        SWEEP.store(true, core::sync::atomic::Ordering::Relaxed);
    }
}

/// マウント mnt は、外したか、はなれたものかもしれない: その最後の 1 つを閉じる人が、返る前に片づける (大きなロックなしの close は、
/// 棚にしまったり、あとで落としたりするので、使わない)
// [lockless]
pub fn adrift(mnt: u32) -> bool {
    LOOSE.load(core::sync::atomic::Ordering::Relaxed) >> (mnt % 64) & 1 != 0
}

/// 表から外した木 (上から) を LIMBO に。connected でなければ、つながったままなのは外せないもの (fixed: 外すと、その下にかくれて
/// いるものが、開いたままのディレクトリから見えてしまう) だけ (Linux の disconnect_mount)
fn shed(mut gone: Table, connected: bool) {
    let cut: Vec<usize> = (0..gone.len()).filter(|&i| !gone[i].is_top() && (!(connected || gone[i].fixed) || gone.upper(i).is_none())).collect();
    for i in cut {
        gone.edit(i).detach();
    }
    LIMBO.get().extend(core::mem::take(&mut *gone));
    settle(LIMBO.get());
    SWEEP.store(true, core::sync::atomic::Ordering::Relaxed);
}

/// 返すのに時間がかかるもの (later に渡す)
pub trait Later {
    /// すこしずつ、時刻 until まで返す (何も借りていないところで呼ぶ: 中でゆずる)。終わったら true
    fn shed(&self, until: u64) -> bool;
}

struct Shed {
    /// 手放したスレッドと、その時刻 (ticks)
    tid: u32,
    at: u64,
    what: Rc<dyn Later>,
}

/// 消したファイルの中身などで、返すのに時間がかかるもの: 借りているもののない、手放した人の
/// システムコールの終わりに、すこしずつゆずりながら (Linux の fput の task_work と、unlinkat がディレクトリのロックを放してからする
/// iput)。前は手放したその場で、大きなロックを持ったまま: 6 万に分かれたファイルを消すと、ほかの人が 20 ms 待った
static LATER: Bkl<Vec<Shed>> = Bkl::new(Vec::new());
static LATER_ANY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn later(what: Rc<dyn Later>) {
    LATER.get().push(Shed { tid: crate::proc::try_current().map_or(0, |p| p.pid), at: crate::timer::ticks(), what });
    LATER_ANY.store(true, core::sync::atomic::Ordering::Relaxed);
    if crate::proc::try_current().is_none() {
        // (休んでいる CPU が手放した: 終わりにくる呼び出しがない)
        kick_flusher();
    }
}

/// later のうち、mine がはいと言うものを、時刻 until まで。みな終わったら true
fn shed_later(mine: impl Fn(&Shed) -> bool, until: u64) -> bool {
    loop {
        let Some(what) = LATER.get().iter().find(|x| mine(x)).map(|x| x.what.clone()) else { return true };
        if !what.shed(until) {
            return false;
        }
        LATER.get().retain(|x| !Rc::ptr_eq(&x.what, &what));
        LATER_ANY.store(!LATER.get().is_empty(), core::sync::atomic::Ordering::Relaxed);
    }
}

/// 手放した人が自分では片づけないもの (終わった、カーネルのスレッド) か、なかなか片づけないもの (手放した呼び出しの中で長く待っている)
fn left(x: &Shed) -> bool {
    crate::timer::ticks() >= x.at + 2 * crate::timer::HZ || crate::proc::find_any(x.tid).is_none_or(|p| p.kthread || p.exiting)
}

/// アドレス空間を捨てたあとに: 写していた消したファイルが later にあれば、書き出しのスレッドにたのむ (もう眠れない)
pub fn leave_later() {
    if LATER_ANY.load(core::sync::atomic::Ordering::Relaxed) {
        kick_flusher();
    }
}

/// ファイルシステム fs を外した: パスの覚えが、その inode を持ったままにしない
pub fn forget_fs(fs: usize) {
    PATHS.get().retain(|_, e| !e.found.as_ref().is_some_and(|(_, x)| x.id().0 == fs));
}

/// tidy に、することがあるか
pub fn untidy() -> bool {
    [&LATER_ANY, &SWEEP, &NAMES_DUE].iter().any(|f| f.load(core::sync::atomic::Ordering::Relaxed))
}

/// 手放したものがあれば、もうだれも使っていない外したマウントを片づける (システムコールの終わりと、プロセスの終わりに)
#[inline]
pub fn tidy() {
    if LATER_ANY.load(core::sync::atomic::Ordering::Relaxed) {
        let me = crate::proc::current().pid;
        shed_later(|x| x.tid == me, u64::MAX);
    }
    if SWEEP.load(core::sync::atomic::Ordering::Relaxed) {
        sweep();
    }
    if NAMES_DUE.load(core::sync::atomic::Ordering::Relaxed) {
        settle_names();
    }
}

#[cold]
fn sweep() {
    use core::sync::atomic::Ordering::SeqCst;
    // 口が閉じたはなれたマウント (Linux の FMODE_NEED_UNMOUNT の dissolve_on_fput)
    let closed: Vec<u32> = DETACHED.get().iter().filter(|(_, d)| d.file.as_ref().is_none_or(|w| w.strong_count() == 0)).map(|(&id, _)| id).collect();
    for d in closed.iter().filter_map(|id| DETACHED.get().remove(id)) {
        shed(d.mounts, true);
    }
    let (dead, mut gone) = (core::mem::take(DEAD.get()), Vec::new());
    let marks = || loose().fold(0, |b, m| b | 1 << (m.id % 64));
    // めじるしを先に: 使っている人を数えるあいだに、大きなロックなしの close が手放したものも、つぎの片づけで見る
    LOOSE.fetch_or(dead.iter().flat_map(|t| t.iter()).fold(marks(), |b, m| b | 1 << (m.id % 64)), SeqCst);
    SWEEP.store_mb(false);
    if !dead.is_empty() || !LIMBO.get().is_empty() {
        // 表から引いて開く途中のものが、数えられるまで待つ
        let _quiet = crate::file::Quiet::new();
        // 閉じたファイルの棚にあるだけのものは、使っていない (in_use)
        if dead.iter().chain([&*LIMBO.get()]).any(|t| t.iter().any(|m| crate::mntuse::used(m.id))) {
            crate::file::shelf_flush_all();
        }
        for mut t in dead {
            if t.iter().any(|m| crate::mntuse::used(m.id)) {
                shed(t, false);
            } else {
                gone.append(&mut t);
            }
        }
        let limbo = LIMBO.get();
        let mut kept = alloc::collections::BTreeSet::new();
        for mut m in core::mem::take(&mut **limbo) {
            // 親がなくなれば、はなれる
            let held = !m.is_top() && kept.contains(&m.parent);
            if !held && !m.is_top() {
                Rc::make_mut(&mut m).detach();
            }
            if held || crate::mntuse::used(m.id) {
                kept.insert(m.id);
                limbo.push(m);
            } else {
                gone.push(m);
            }
        }
        settle(limbo);
    }
    LOOSE.store_mb(marks());
    if gone.is_empty() {
        return;
    }
    // どこにもマウントしていないファイルシステムに知らせる (Linux の deactivate_super と kill_sb: FUSE は切る)
    let mut left: alloc::collections::BTreeSet<usize> = all_roots().iter().map(|r| r.id().0).collect();
    for m in &gone {
        if left.insert(m.fs()) {
            m.root.unmounted();
        }
    }
    for (i, m) in gone.into_iter().enumerate() {
        drop(m);
        if i % 256 == 255 {
            crate::proc::give_way();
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

/// path が base の下か (base 自身も) を、ものとして: path か、その上のどれかが、base と同じファイルシステムの同じところか。名前で
/// 見えないもの (印つき) は、文字ではくらべられない (Linux の landlock は inode でくらべながら、マウントをこえて上へ行く)
pub fn beneath_far(path: &str, base: &str) -> bool {
    let Some(b) = at(base, false, |l, i, rel| (l[i].fs(), l[i].place(rel))) else { return false };
    at(path, false, |l, i, rel| {
        let (mut i, mut rel) = (i, String::from(rel));
        loop {
            if l[i].fs() == b.0 && under(&l[i].place(&rel), &b.1) && under(&b.1, l[i].root_path.trim_matches('/')) {
                return true;
            }
            // マウント先そのもの (かくれている) は見ない (Linux の landlock の jump_up)
            loop {
                let Some(p) = l.upper(i) else { return false };
                (i, rel) = (p, String::from(&*l[i].point));
                if let Some((dir, _)) = rel.rsplit_once('/').or((!rel.is_empty()).then_some(("", ""))) {
                    rel = dir.into();
                    break;
                }
            }
        }
    })
    .unwrap_or(false)
}

/// path の名前の、そのファイルシステムの中でのパス (先頭 / なし。mountinfo の 4 つめの続き)
fn place(path: &str) -> String {
    at(path, true, |l, i, rel| l[i].place(rel)).unwrap_or_else(|| home::plain(path).into())
}

/// ディレクトリ dir の中の name (たどったあとのパス full) に、マウントがかぶせてあるか。いまの namespace でなら Err(EBUSY)
/// (Linux の is_local_mountpoint: 名前を変えるのも消すのもできない)。ほかの namespace でだけなら、その (namespace, マウント)
/// の番号 (消したら detach_mounts へ)。rmdir なら Some(true)、unlink なら Some(false): 種類が合わないものは見ない (呼ぶ側が
/// ENOTDIR か EISDIR に)
pub fn mounts_on(dir: &InodeRef, name: &str, full: &str, rmdir: Option<bool>) -> Result<Vec<(u64, u32)>, i64> {
    const EBUSY: i64 = 16;
    let fs = dir.id().0;
    // 引く前にふるう: マウント先の終わりの名前が同じものがあるか
    let named = |l: &Table| l.find_under(Index::name(fs, name), |m| m.at.0 == fs && l.by_id(m.parent).is_some_and(|p| m.point_name(&l[p]) == name));
    let near: Vec<Rc<MountNs>> = all_tables().into_iter().filter(|n| named(&n.list.borrow())).collect();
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
    let mine = if is_dir { String::new() } else { place(full) };
    let mut away = Vec::new();
    for ns in near {
        let l = ns.list.borrow();
        l.find_under(Index::at(ino.id(), 0), |m| {
            if m.at == ino.id() && !m.is_top() && (is_dir || l.by_id(m.parent).is_some_and(|p| l[p].place(&m.point) == mine)) {
                away.push((ns.id, m.id));
            }
            false
        });
        if away.last().is_some_and(|a| a.0 == here.id) {
            return Err(-EBUSY);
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
            let Some(i) = l.by_id(id) else { continue };
            take_tree(&mut l, i)
        };
        dropped(&ns, gone, true);
    }
}

/// 名前を変えたもの: from から to へ (変えた人の namespace の、たどったあとのパス。先頭 / なし)
pub struct Moved<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub ino: &'a InodeRef,
}

/// ファイルシステムの中のパスの書きかえ 1 つ: from にある id のものと、dir ならその下のものは to へ
struct Shift {
    from: String,
    to: String,
    id: (usize, u64),
    dir: bool,
}

impl Shift {
    /// p の新しいパス。key は p の inode (0 はわからない): 同じパスでもほかのもの (消したあとに作りなおしたもの) は変えない
    fn apply(&self, p: &str, key: u64) -> Option<String> {
        if p == self.from {
            (key == 0 || key == ino_key(self.id)).then(|| self.to.clone())
        } else {
            (self.dir && under(p, &self.from)).then(|| join_rel(&self.to, below(p, &self.from)))
        }
    }

    /// 根がファイルシステムの中の rp のマウントで、中の名前が変わるか。根そのもの (か、その上) の名前が変わっても、マウントの中の
    /// 名前は変わらない。bind の外へ出たものは、もう名前がない
    fn inside(&self, rp: &str) -> bool {
        self.from != rp && under(&self.from, rp) && under(&self.to, rp)
    }
}

/// 根が root (ファイルシステムの中のパス) のマウントの中の rel (inode は key) の、書きかえ steps のあとの名前 (変わらなければ None)
fn shifted(steps: &[Shift], root: &str, rel: &str, key: u64) -> Option<String> {
    let rp = root.trim_matches('/');
    let mut inside = steps.iter().filter(|s| s.inside(rp)).peekable();
    inside.peek()?;
    let p = join_rel(rp, rel);
    inside.find_map(|s| s.apply(&p, key)).map(|n| below(&n, rp).into())
}

/// どの namespace のものでもない表
fn apart() -> impl Iterator<Item = &'static Table> {
    DETACHED.get().values().map(|d| &d.mounts).chain([&*LIMBO.get()]).chain(DEAD.get().iter())
}

fn loose() -> impl Iterator<Item = &'static Rc<Mount>> {
    apart().flat_map(|t| t.iter())
}

/// 名前を変えた 1 度ぶん (入れかえなら steps は 2 つ)
struct Rename {
    /// これよりあとの版でたしかめた名前には、もう入っている
    ver: u64,
    steps: Vec<Shift>,
    /// 根の名前が変わったマウント (bind のもと) と、その前の名前 (Mount::root_path)
    roots: Vec<(u32, Rc<Text>)>,
}

/// 名前を変えたことの控え (古いものから)。覚えている名前 (home::Spot) は、使うときに、たしかめた版よりあとのものを当てて直す
struct Renames {
    all: alloc::collections::VecDeque<Rename>,
    /// 控えの文字の長さ
    bytes: usize,
    /// これより前の版でたしかめた名前は、もう直せない (控えを捨てた)
    lost: u64,
    /// 前に、みなの名前を直しはじめたときの版 (settle_names)
    settled: u64,
    /// つぎに直すのは、控えがいくつになったら
    due: usize,
}

static RENAMES: Bkl<Renames> = Bkl::new(Renames { all: alloc::collections::VecDeque::new(), bytes: 0, lost: 0, settled: 0, due: Renames::STEP });
static NAMES_DUE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// だれかが settle_names の中
static NAMES_BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

impl Renames {
    /// みなの名前を直すまでにためる数
    const STEP: usize = 512;
    /// 控えの文字がこれをこえたら、名前を変える人は、片づくまで先へ進まない
    const MOST: usize = 4 << 20;

    fn add(&mut self, r: Rename) {
        self.bytes += r.size();
        self.all.push_back(r);
        if self.all.len() >= self.due || self.bytes > Renames::MOST / 4 {
            NAMES_DUE.store(true, core::sync::atomic::Ordering::Relaxed);
        }
    }

    /// 版 ver よりあとに、名前 path もその上のディレクトリの名前も、変わっていない (わからなければ false)
    fn missed(&self, path: &str, ver: u64) -> bool {
        let Some((fs, p)) = at(path, true, |l, i, rel| (l[i].fs(), l[i].place(rel))) else { return false };
        let hit = |s: &Shift| s.id.0 == fs && (under(&p, &s.from) || under(&p, &s.to));
        ver >= self.lost && !self.all.iter().rev().take_while(|r| r.ver > ver).any(|r| r.steps.iter().any(hit))
    }

    /// 控えの k 番めからあとに、マウント m の根の名前だったもの
    fn root<'a>(&'a self, k: usize, m: &'a Mount) -> &'a str {
        self.all.range(k..).find_map(|r| r.roots.iter().find(|x| x.0 == m.id)).map_or(&m.root_path, |x| &x.1)
    }

    /// 版 ver のとき、マウント m の中の rel (inode は key) だったものの、いまの名前 (同じなら None)。もう直せなければ、消したものと同じ
    /// 名前に: 前の名前のままにすると、そこにいまある、ほかのものを指す
    fn replay(&self, m: &Mount, rel: &str, key: u64, ver: u64) -> Option<String> {
        if ver < self.lost {
            return (!rel.is_empty() && !rel.ends_with(DELETED)).then(|| alloc::format!("{}{}", rel, DELETED));
        }
        let from = self.all.partition_point(|r| r.ver <= ver);
        let (mut new, mut root) = (None, None);
        for (k, r) in self.all.range(from..).enumerate() {
            if r.steps[0].id.0 != m.fs() {
                continue;
            }
            let rp = *root.get_or_insert_with(|| self.root(from + k, m));
            if let Some(n) = shifted(&r.steps, rp, new.as_deref().unwrap_or(rel), key) {
                new = Some(n);
            }
            if r.roots.iter().any(|x| x.0 == m.id) {
                root = None;
            }
        }
        new
    }
}

impl Rename {
    fn size(&self) -> usize {
        self.steps.iter().map(|s| s.from.len() + s.to.len() + 64).sum::<usize>() + self.roots.iter().map(|r| r.1.len() + 32).sum::<usize>()
    }
}

/// マウント id (ふつうは namespace ns の中) と、いまあるところ (はなれていれば 0) を f に
fn with_mount<T>(id: u32, ns: u64, f: impl FnOnce(&Mount, u64) -> T) -> Option<T> {
    let here = current_mnt();
    let tables = if here.id == ns { alloc::vec![here] } else { all_tables() };
    for t in tables.iter().filter(|t| t.id == ns) {
        let l = t.list.borrow();
        if let Some(i) = l.by_id(id) {
            return Some(f(&l[i], ns));
        }
    }
    if let Some(m) = apart().find_map(|l| l.by_id(id).map(|i| &l[i])) {
        return Some(f(m, 0));
    }
    all_tables().iter().find_map(|t| {
        let l = t.list.borrow();
        l.by_id(id).map(|i| (l[i].clone(), t.id))
    })
    .map(|(m, ns)| f(&m, ns))
}

/// s の名前が、たしかめたときから変わっていれば、いまの (名前, そのうちマウント先の長さ, マウントのある namespace)
pub fn moved(s: &Spot) -> Option<(String, usize, u64)> {
    let (ns, ver) = s.told();
    with_mount(s.mnt(), ns, |m, ns| {
        let new = RENAMES.get().replay(m, s.rel(), s.key(), ver);
        let rel = new.as_deref().unwrap_or(s.rel());
        (!s.is(&m.target, rel, ns)).then(|| (join_rel(&m.target, rel), m.target.len(), ns))
    })?
}

/// 控えがたまったら: みなの覚えている名前を直して、古い控えを捨てる。名前を変えた人が、ゆずりながら (512 回に 1 度なので、1 回あたりは
/// わずか)。見て回るあいだに、まだ見ていない人から見おわった人へ渡ったもの (fork、ソケットで送った fd) は、つぎのときに直すので、
/// 捨てるのは、前に見て回ったときより前の控えだけ。だれかが使っている途中で直せないものがあれば捨てないが、たまりすぎたら、2 度とも
/// 直せなかったものの名前はあきらめる (Renames::lost)
#[cold]
fn settle_names() {
    use core::sync::atomic::Ordering::Relaxed;
    if NAMES_BUSY.swap(true, Relaxed) {
        return;
    }
    NAMES_DUE.store(false, Relaxed);
    let ver = mounts_ver();
    let all = crate::proc::settle_names();
    let log = RENAMES.get();
    if all || log.bytes > Renames::MOST {
        while let Some(r) = log.all.pop_front_if(|r| r.ver <= log.settled) {
            log.bytes -= r.size();
            log.lost = r.ver;
        }
        log.settled = ver;
    }
    log.due = log.all.len() + Renames::STEP;
    NAMES_BUSY.store(false, Relaxed);
    crate::proc::wakeup(names_chan());
}

fn names_chan() -> usize {
    &raw const RENAMES as usize
}

/// 名前を変える前に (まだ何も引いていないところで): 控えがたまりすぎていれば、先に片づける。だれかが片づけていれば、待つ
pub fn renames_ready() -> Result<(), i64> {
    crate::cell::may_sleep("may wait for names");
    while RENAMES.get().bytes > Renames::MOST {
        if NAMES_BUSY.load(core::sync::atomic::Ordering::Relaxed) {
            crate::proc::sleep_killable_until(names_chan(), crate::timer::ticks() + crate::timer::HZ / 10 + 1)?;
        } else {
            settle_names();
        }
    }
    Ok(())
}

/// 消したディレクトリの名前につける印 (Linux の d_path と同じ)
pub const DELETED: &str = " (deleted)";

/// ディレクトリ ino を消した (rmdir か、rename で上書きした): そこを cwd か根にしているプロセスの、覚えている名前に印をつける。同じ名前で
/// 作りなおしたほかのディレクトリを指さないように (Linux は dentry を持つ)。だれかがそこにいそうなとき (proc::seated) だけ呼ぶ
pub fn removed(ino: &InodeRef) {
    let key = ino_key(ino.id());
    crate::proc::reseat(&|_, s| (s.mnt() != 0 && s.key() == key && !s.text().ends_with(DELETED)).then(|| s.deleted()));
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

/// これから ino の名前を変える: 版を進めて、大きなロックなしの道を止める。変えおわるまで、前の名前で引いた答えは使わない
/// (引いたあとに版を見なおす: statc::find)
pub fn renaming(ino: &InodeRef) {
    next_ver(ino.meta().is_dir());
}

/// 名前を変えた (rename。2 つを入れかえたなら moves は 2 つ): 控えに足して (Renames)、マウント先と bind のもとの名前を直す。どの
/// namespace のものも。ディレクトリでなければ、ほかに持っている人のいるときだけ呼ぶ (Inode::others)
pub fn renamed(moves: &[Moved]) {
    let steps: Vec<Shift> = moves.iter().map(|m| Shift { from: place(m.from), to: place(m.to), id: m.ino.id(), dir: m.ino.meta().is_dir() }).collect();
    let (mut roots, mut changed) = (Vec::new(), Vec::new());
    for t in all_tables() {
        if t.list.borrow().touched(&steps) && refit(&mut t.list.borrow_mut(), &steps, &mut roots) {
            changed.push(t);
        }
    }
    for l in DETACHED.get().values_mut().map(|d| &mut d.mounts).chain([LIMBO.get()]).chain(DEAD.get().iter_mut()) {
        if l.touched(&steps) {
            refit(l, &steps, &mut roots);
        }
    }
    let dirs = steps.iter().any(|s| s.dir);
    RENAMES.get().add(Rename { ver: mounts_ver() + 1, steps, roots });
    next_ver(dirs);
    for t in changed {
        mounts_changed(&t);
    }
}

/// 表 l のうち、steps で名前の変わったものを通るマウント先 (親の中の名前) と、bind のもと (ファイルシステムの中のパス) を直す。
/// 根の名前の変わったものは、前の名前を roots に。マウント先が変われば true
fn refit(l: &mut Table, steps: &[Shift], roots: &mut Vec<(u32, Rc<Text>)>) -> bool {
    let new = |i: usize| {
        let m = &l[i];
        let point = l.upper(i).filter(|&p| l[p].fs() == steps[0].id.0).and_then(|p| shifted(steps, &l[p].root_path, &m.point, ino_key(m.at)));
        let root = steps.iter().filter(|s| s.id.0 == m.fs()).find_map(|s| s.apply(m.root_path.trim_matches('/'), ino_key(m.root.id())));
        (point.is_some() || root.is_some()).then_some((i, point, root))
    };
    // 変えるのは、みな引いてから (親の根の名前は、変える前のもので見る)
    let new: Vec<_> = (0..l.len()).filter_map(new).collect();
    let moved = new.iter().any(|n| n.1.is_some());
    for (i, point, root) in new {
        let m = l.edit(i);
        if let Some(p) = point {
            m.point = p.into();
        }
        if let Some(r) = root {
            roots.push((m.id, core::mem::replace(&mut m.root_path, Rc::new(alloc::format!("/{}", r).into()))));
        }
    }
    if moved {
        settle(l);
    }
    moved
}

/// ファイルかディレクトリ from (たどったあと) の名前を to にしてよいか: 長くなるなら、中を使っている人の覚えている文字もみな長くなる
/// (renamed)。それでメモリを使いすぎるなら ENOMEM (aios がえらんだちがい (deep-path))
pub fn may_move(from: &str, to: &str) -> Result<(), i64> {
    let longer = to.len().saturating_sub(from.len());
    if longer == 0 {
        return Ok(());
    }
    // みながそこを使っていても、まだ持てるなら、数えない
    if home::may_grow(longer * crate::mntuse::all()).is_ok() {
        return Ok(());
    }
    let (fs, from) = (at(from, true, |l, i, _| l[i].fs()), place(from));
    let inside = |l: &Table, i: usize, rel: &str| Some(l[i].fs()) == fs && under(&l[i].place(rel), &from);
    let mut n = 0;
    crate::proc::each_spot(&mut |s| n += at(&home::mark(s.mnt(), s.now().rel()), false, inside).unwrap_or(false) as usize);
    for t in all_tables() {
        let l = t.list.borrow();
        if (0..l.len()).any(|i| l.upper(i).is_some_and(|p| inside(&l, p, &l[i].point))) {
            n += 2 * l.len();
        }
    }
    home::may_grow(longer * n)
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
/// たしかめは Linux と同じ順: new が外から受けついだもの (fixed) なら EINVAL、new か old が根と同じマウントにあれば EBUSY、根が
/// マウントの根でない、根のマウントに親がない (はじめの namespace の根: Linux の rootfs と同じに見る。からっぽの namespace の
/// nullfs も)、new がマウントの根でない、old が new の下にない、new が根の下にない、は EINVAL。
/// それから、new のマウント (N) を根のマウント (R) のいたところへ、R を old へつなぎかえる。根そのものだった cwd と根は N へ
/// (Linux の chroot_fs_refs)
pub fn pivot_root(root: &str, new: &str, old: &str, old_dir: &InodeRef) -> Result<(), i64> {
    const EBUSY: i64 = 16;
    let ns = current_mnt();
    let (top, r, n) = {
        let mut l = ns.list.borrow_mut();
        let (Some((ri, rrel)), Some((ni, nrel)), Some((oi, orel))) = (locate(&l, root, false), locate(&l, new, false), locate(&l, old, false)) else {
            return Err(crate::why::inval());
        };
        if l[ni].fixed {
            return Err(crate::why::inval());
        }
        if ni == ri || oi == ri {
            return Err(-EBUSY);
        }
        if !rrel.is_empty() || (l[ri].is_top() && (is_init_mnt(&ns) || crate::nullfs::is(&l[ri].root))) {
            return Err(crate::why::inval());
        }
        let (r, n) = (l[ri].id, l[ni].id);
        if !nrel.is_empty() || l[ni].is_top() || !climb(&l, oi, orel, Some((n, ""))).1 || !climb(&l, ni, "", Some((r, ""))).1 {
            return Err(crate::why::inval());
        }
        home::may_hold(&join_rel(&l[oi].target, orel), l.len())?;
        let first = l[0].id == r;
        // R のいたところへ N (外せない印も)
        let top = l[ri].is_top();
        let (parent, point, at, on, fixed) = (if top { n } else { l[ri].parent }, l[ri].point.clone(), l[ri].at, l[ri].on.clone(), l[ri].fixed);
        let (o, orel) = (l[oi].id, String::from(orel));
        let m = l.edit(ni);
        (m.parent, m.point, m.at, m.on, m.fixed) = (parent, point, at, on, fixed);
        let m = l.edit(ri);
        (m.parent, m.point, m.at, m.on, m.fixed) = (o, orel.into(), old_dir.id(), Some(old_dir.clone()), false);
        settle(&mut l);
        (first, r, n)
    };
    mounts_changed(&ns);
    // 根そのものだった cwd と根は N へ。N が namespace の根で、いちばん上に見えているなら、「いまの根」(Spot::root) に
    let to = {
        let l = ns.list.borrow();
        let i = l.by_id(n).unwrap_or(0);
        let mut s = Spot::from_parts(String::from(&*l[i].target), n, l[i].target.len(), ns.id);
        s.mine(l[i].root.id());
        if l[i].is_top() && l.deepest("", false) == i { Spot::root() } else { s }
    };
    crate::proc::reseat(&|who, s| {
        let at_r = if s.is_root() { top && who == ns.id } else { s.mnt() == r && s.rel().is_empty() };
        (at_r && !(s.is_root() && to.is_root())).then(|| to.clone())
    });
    crate::file::shelf_flush_all();
    // 知らせは R、それから N (どちらも動かしたもの: Linux の pivot_root の mnt_notify_add)
    for id in [r, n] {
        mnt_note(&ns, id, notify::FS_MNT_ATTACH | notify::FS_MNT_DETACH);
    }
    Ok(())
}

/// i 番めのマウントの rel の名前を、stop (マウントの番号と、その中のパス) から。着かなければ (か、なければ) 木のいちばん上から。着いたか
/// (Linux の prepend_path)
fn climb(l: &Table, i: usize, rel: &str, stop: Option<(u32, &str)>) -> (String, bool) {
    let (mut i, mut rel, mut parts) = (i, rel, Vec::new());
    let there = loop {
        if let Some((id, base)) = stop
            && l[i].id == id
            && under(rel, base)
        {
            parts.push(below(rel, base));
            break true;
        }
        parts.push(rel);
        match l.upper(i) {
            Some(p) => (i, rel) = (p, &l[i].point),
            None => break false,
        }
    };
    parts.retain(|p| !p.is_empty());
    parts.reverse();
    (parts.join("/"), there)
}

/// l のマウントそれぞれの、プロセスの根 root からの名前。根の外のものは None (みなを 1 度なめるだけ: climb を 1 つずつより速い)
fn points<'a>(l: &'a [Rc<Mount>], root: &Spot) -> Vec<Option<&'a str>> {
    let Some(r) = Some(root.mnt()).filter(|&m| m != 0) else { return l.iter().map(|m| Some(&*m.target)).collect() };
    let base = l.iter().find(|m| m.id == r).map_or(String::new(), |m| join_rel(&m.target, root.rel()));
    let mut inside = alloc::collections::BTreeSet::new();
    let mut see = |m: &'a Mount| {
        let here = if m.id == r { root.rel().is_empty() } else if m.parent == r { under(&m.point, root.rel()) } else { inside.contains(&m.parent) };
        (here && inside.insert(m.id)).then(|| below(&m.target, &base))
    };
    l.iter().map(|m| see(m)).collect()
}

// ---- はなれたマウントと、マウントを移す・印を変える (新しい mount の API: newmount.rs) ----

/// はなれたマウントの木 (fsmount と open_tree の OPEN_TREE_CLONE: Linux の無名のマウントの namespace)。根のマウントと、
/// いっしょに写した下のもの (target は根からの相対。根は "")。口 (O_PATH の fd) が閉じたら捨てる
struct Detached {
    /// 無名の namespace の番号 (Linux の alloc_mnt_ns の MNT_NS_ANON も番号を 1 つ使う)
    ns: u64,
    mounts: Table,
    file: Option<alloc::rc::Weak<crate::cell::RefCell<crate::file::OpenFile>>>,
}

static DETACHED: Bkl<alloc::collections::BTreeMap<u32, Detached>> = Bkl::new(alloc::collections::BTreeMap::new());

/// はなれたマウント id の根のパス (印つき)。中のものはその下
pub fn detached_path(id: u32) -> String {
    home::mark(id, "")
}

/// path がはなれたマウントの木の中なら、その木の根の番号
pub fn detached_id(path: &str) -> Option<u32> {
    let id = home::split(path)?.0;
    DETACHED.get().iter().find(|(_, d)| d.mounts.by_id(id).is_some()).map(|(&k, _)| k)
}

/// 作ったファイルシステムの根を、はなれたマウントに (fsmount)。番号を返す
pub fn detached_new(root: InodeRef, source: &str, fstype: &str, ro: bool, attrs: u32) -> Result<u32, i64> {
    let mut m = Mount::new(root, source, fstype, ro, attrs);
    m.locked = not_revealing(&m)?;
    Ok(detach(alloc::vec![Rc::new(m)]))
}

/// 作ったのに、マウントしなかったファイルシステム (mount(2) のとちゅうでだめになった、fsmount しないで口を閉じた): 口のない、はなれた
/// マウントにして捨てる。ほかにマウントがなければ、片づけ (sweep) が Inode::unmounted を呼んで、装置を放す
pub fn unused(root: InodeRef) {
    detach(alloc::vec![Rc::new(Mount::new(root, "none", "none", true, 0))]);
}

/// 木 mounts を、はなれたマウントに。番号を返す
fn detach(mounts: Vec<Rc<Mount>>) -> u32 {
    let mounts: Table = mounts.into();
    let id = mounts[0].id;
    LOOSE.fetch_or(mounts.iter().fold(0, |b, m| b | 1 << (m.id % 64)), core::sync::atomic::Ordering::Relaxed);
    // 口ができなければ (EMFILE)、このシステムコールの終わりに捨てる
    SWEEP.store(true, core::sync::atomic::Ordering::Relaxed);
    DETACHED.get().insert(id, Detached { ns: crate::ns::next_id(), mounts, file: None });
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
    may_copy(path, &ino)?;
    Ok(detach(copy_tree(path, ino, recursive)?))
}

/// はなれたマウント id の木 (statmount の STATMOUNT_BY_FD で見る。target は根からの相対。根が先) と、無名の namespace の番号
pub fn detached_views(id: u32) -> (Vec<Rc<Mount>>, u64) {
    DETACHED.get().get(&id).map_or((Vec::new(), 0), |d| (d.mounts.all.clone(), d.ns))
}

/// はなれたマウント id を to (たどったあと) に置く (move_mount)。根と to のディレクトリかどうかがちがえば EINVAL
pub fn detached_attach(id: u32, to: &str) -> Result<(), i64> {
    check_mnt(to)?;
    let dir = resolve("", to, true)?;
    let is_dir = DETACHED.get().get(&id).ok_or_else(crate::why::inval)?.mounts[0].root.meta().is_dir();
    if is_dir != dir.meta().is_dir() {
        return Err(crate::why::inval());
    }
    let v = DETACHED.get().get(&id).ok_or_else(crate::why::inval)?.mounts.all.clone();
    if v.iter().any(|m| loops(m)) {
        return Err(-ELOOP);
    }
    attach(v, to, dir)?;
    DETACHED.get().remove(&id);
    Ok(())
}

/// 覚えているパス p (here() の文字) を、読む人の根 (chroot) からのパスに (Linux の d_path: /proc の fd、cwd、root、exe、maps)。根の
/// 外のものは、namespace の根から。どこにもつながらないものは、そのマウントの根から
pub fn seen(p: &str) -> String {
    let p = p.trim_start_matches('/');
    let f = crate::proc::current().files();
    let top = f.root();
    if !p.starts_with('\0') && !top.starts_with('\0') {
        return alloc::format!("/{}", if under(p, &top) { below(p, &top) } else { p });
    }
    let top = f.root_spot();
    let stop = Some((top.mnt(), top.rel())).filter(|s| s.0 != 0);
    let name = at(p, false, |l, i, rel| climb(l, i, rel, stop).0);
    alloc::format!("/{}", name.as_deref().unwrap_or(home::plain(p)))
}

/// p の、プロセスの根 root からの名前 (getcwd)。根から届かないもの (根の外、ほかの namespace、はなれたマウント) は None
pub fn seen_under(p: &str, root: &Spot) -> Option<String> {
    if root.is_root() {
        return ours(p);
    }
    let stop = Some((root.mnt(), root.rel())).filter(|s| s.0 != 0)?;
    at(p, false, |l, i, rel| climb(l, i, rel, Some(stop))).filter(|c| c.1).map(|c| c.0)
}

/// いまの namespace のマウントのパス p の、その根からの名前: 上にほかのものをかぶせていて、名前では見えなくても (AppArmor のくらべる
/// 名前: Linux の d_absolute_path と our_mnt)。ほかの namespace のものと、はなれたマウントは None
pub fn ours(p: &str) -> Option<String> {
    match home::split(p) {
        None => return Some(p.into()),
        Some((0, name)) => return Some(name.into()),
        _ => {}
    }
    let ns = current_mnt();
    let l = ns.list.borrow();
    locate(&l, p, false).map(|(i, rel)| join_rel(&l[i].target, rel))
}

/// マウントの根 from を、その下のマウントごと to へ移す (move_mount と mount(2) の MS_MOVE: Linux の do_move_mount)。
/// from がマウントの根でなければ EINVAL、ディレクトリかどうかがちがえば EINVAL、namespace の根と外から受けついだもの (fixed) は
/// EINVAL、to が from の木の中なら ELOOP。覚えている名前も新しく (turn)
pub fn move_mount(from: &str, to: &str) -> Result<(), i64> {
    check_mnt(to)?;
    let ns = current_mnt();
    let find = |l: &Table| locate(l, from, false).filter(|(_, rel)| rel.is_empty()).map(|(i, _)| i).ok_or_else(crate::why::inval);
    find(&ns.list.borrow())?;
    let dir = resolve("", to, true)?;
    let id = {
        let mut l = ns.list.borrow_mut();
        let i = find(&l)?;
        if l[i].root.meta().is_dir() != dir.meta().is_dir() || l[i].is_top() || l[i].fixed {
            return Err(crate::why::inval());
        }
        let (p, point, dir) = landing(&l, to, dir)?;
        let inside = l.tree(i);
        if inside[p] {
            return Err(-ELOOP);
        }
        home::may_hold(&join_rel(&l[p].target, &point), inside.iter().filter(|&&x| x).count())?;
        let up = l[p].id;
        let m = l.edit(i);
        (m.parent, m.point, m.at, m.on) = (up, point.into(), dir.id(), Some(dir));
        let id = m.id;
        settle(&mut l);
        id
    };
    mounts_changed(&ns);
    // 動かしたのは上のマウントだけ (下のものは親ごと)
    mnt_note(&ns, id, notify::FS_MNT_ATTACH | notify::FS_MNT_DETACH);
    Ok(())
}

/// path (たどったあと) がマウントの根なら (根の inode, 種類) (fspick と mount_setattr: Linux の path_mounted)
pub fn mount_root(path: &str) -> Option<(InodeRef, String)> {
    at(path, false, |l, i, rel| rel.is_empty().then(|| (l[i].root.clone(), String::from(&**l[i].fstype))))?
}

/// マウントの根 path の印を変える (mount_setattr: set を足して clr を外す。ATTR_RDONLY は読むだけ)。recursive なら下の
/// マウントも。根でなければ EINVAL、外せない印 (Mount::locked) が外れるなら、どれも変えずに EPERM
pub fn set_mount_attrs(path: &str, set: u32, clr: u32, recursive: bool) -> Result<(), i64> {
    let want = |m: &Mount| ((m.attrs | if m.ro { ATTR_RDONLY } else { 0 }) & !clr) | set;
    let change = |l: &mut Table, at: Option<usize>| {
        let i = at.ok_or_else(crate::why::inval)?;
        let all: Vec<usize> = if recursive { l.tree(i).iter().enumerate().filter(|x| *x.1).map(|x| x.0).collect() } else { alloc::vec![i] };
        // 先にみな見て (写しで)、だめなものがなければ変える (Linux の mount_setattr_prepare)
        all.iter().try_for_each(|&k| Mount::clone(&l[k]).set_attrs(want(&l[k])))?;
        all.iter().try_for_each(|&k| {
            let a = want(&l[k]);
            l.edit(k).set_attrs(a)
        })
    };
    if let Some(d) = detached_id(path).and_then(|id| DETACHED.get().get_mut(&id)) {
        let at = marked(&d.mounts, path).filter(|(_, rel)| rel.is_empty()).map(|(i, _)| i);
        return change(&mut d.mounts, at);
    }
    let ns = current_mnt();
    let at = locate(&ns.list.borrow(), path, false).filter(|(_, rel)| rel.is_empty()).map(|(i, _)| i);
    change(&mut ns.list.borrow_mut(), at)?;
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

/// path (先頭 / なし、たどったあと) をふくむマウントの番号と根 (open_by_handle_at が、そのファイルシステムでハンドルを解く。
/// 中のものの名前は name_of で)
pub fn mount_root_of(path: &str) -> Option<(u32, InodeRef)> {
    at(path, false, |l, i, _| (l[i].id, l[i].root.clone()))
}

/// path (先頭 / なし、たどったあと) をふくむマウントの番号と、path がそのマウントの根か (statx の stx_mnt_id と
/// STATX_ATTR_MOUNT_ROOT、fdinfo の mnt_id)
pub fn mount_of(path: &str) -> (u64, bool) {
    at(path, false, |l, i, rel| (l[i].id as u64, rel.is_empty())).unwrap_or_else(|| home::split(path).map_or((0, false), |(id, rel)| (id as u64, rel.is_empty())))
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

/// /proc/PID/mountinfo (Linux の show_mountinfo): ns の表を、root (chroot の根) から見たもの。
///   番号 親の番号 major:minor 根 マウント先 マウントの印 - 種類 もと ファイルシステムの印
/// 伝わり方 (shared: など) は、aios のマウントはいつも private なので出さない。root の外にあるマウントは出さない (Linux の
/// seq_path_root の SEQ_SKIP)
pub fn mountinfo_text_of(ns: Option<Rc<MountNs>>, root: &Spot) -> Result<String, i64> {
    let ns = ns.unwrap_or_else(init_mnt);
    // 並びの写しから (マウントは分けあう): たくさんあれば、書くあいだに大きなロックをゆずる
    let l = ns.list.borrow().all.clone();
    let mut s = String::new();
    for (n, (m, point)) in l.iter().zip(points(&l, root)).enumerate().skip(null_covered(&l) as usize) {
        now_and_then(n);
        let Some(point) = point else { continue };
        let (dev, sb) = (fs_dev(m.fs()), if sb_ro(m.fs()) { "ro" } else { "rw" });
        crate::heap::line(&mut s, format_args!("{} {} {}:{} {} /{} {} - {} {} {}{}\n", m.id, m.parent, dev.0, dev.1, mangle(&m.root_path, false), mangle(point, false), mnt_opts(m.ro, m.attrs), mangle(&m.fstype, true), mangle(&m.source, true), sb, fs_opts(m.fs())))?;
    }
    Ok(s)
}

/// からっぽの namespace の根 (nullfs) に、ほかのものをかぶせたか: 中のプロセスは、かぶせたものに chroot していて、下の
/// nullfs は見えない (aios の / は、いつもいちばん上のもの)
fn null_covered(l: &[Rc<Mount>]) -> bool {
    l.first().is_some_and(|t| crate::nullfs::is(&t.root)) && l.len() > 1
}

/// /proc/mounts (いまの表)
pub fn mounts_text() -> Result<String, i64> {
    mounts_text_of(crate::proc::current_mnt())
}

/// /proc/PID/mounts (ns の表。None ははじめのもの)
pub fn mounts_text_of(ns: Option<Rc<MountNs>>) -> Result<String, i64> {
    let ns = ns.unwrap_or_else(init_mnt);
    let l = ns.list.borrow().all.clone();
    let mut s = String::new();
    for (n, m) in l.iter().enumerate().skip(null_covered(&l) as usize) {
        now_and_then(n);
        // 印は Linux の show_vfsmnt: マウントの印 (rw か ro、nosuid ...、relatime) とファイルシステムのオプション
        let opts = mnt_opts(m.ro || sb_ro(m.fs()), m.attrs);
        crate::heap::line(&mut s, format_args!("{} /{} {} {}{} 0 0\n", mangle(&m.source, true), mangle(&m.target, false), mangle(&m.fstype, true), opts, fs_opts(m.fs())))?;
    }
    Ok(s)
}

/// マウントしているすべてのファイルシステムを書き出す (sync)
pub fn sync_all() {
    // MAP_SHARED で書いたページを先にファイルへ
    crate::vm::sync_shared(false, |_| true);
    let _ = sync_roots(&[]);
}

/// 電源を切る前に (sync_all のあと): どのファイルシステムも、きれいに止めた印をつける。loop の上のものの印は、下のもののファイルへの
/// 書きなので (ファイルの時刻が変われば、下のもののジャーナルにまた「回復がいる」印が立つ)、上のものから
pub fn settle_all() {
    for r in newest_first() {
        r.settle();
    }
}

/// マウントしているファイルシステムの根を、あとからつけたものから (loop の上のものは、下のものよりあと)。同じものは 1 度
fn newest_first() -> impl Iterator<Item = InodeRef> {
    let m: alloc::collections::BTreeMap<usize, InodeRef> = all_roots().into_iter().map(|r| (r.id().0, r)).collect();
    m.into_values().rev()
}

/// マウントしているファイルシステムの根 (どの namespace のものも、はなれたマウントと、外したのにまだ使っているものも。同じものが
/// 何度も入っていることがある)
fn all_roots() -> Vec<InodeRef> {
    let mut roots: Vec<InodeRef> = loose().map(|m| m.root.clone()).collect();
    for t in all_tables() {
        roots.extend(t.list.borrow().iter().map(|m| m.root.clone()));
    }
    roots
}

/// 同じ装置を、もうマウントしているか (find は、その装置の、まだあるファイルシステムの番号)。外したばかりのものは、いま書いて止めて
/// いるか、書き出しのスレッドなどが少しのあいだ持っている: なくなるのを待つ (Linux の grab_super)。使いまわすと、読むだけかの印も、
/// 覚えた中身も、外す前のものになる
pub fn still_mounted(find: &dyn Fn() -> Option<usize>) -> Result<bool, i64> {
    let end = crate::timer::uptime_ns() + 30_000_000_000;
    while let Some(fs) = find() {
        if fs_mounted(fs) {
            return Ok(true);
        }
        let now = crate::timer::uptime_ns();
        if now >= end {
            return Err(-16);
        }
        crate::proc::sleep_until_ns(&raw const GONE_FS as usize, now + 1_000_000)?;
    }
    Ok(false)
}

/// ファイルシステム fs が、どこかにマウントしてあるか
pub fn fs_mounted(fs: usize) -> bool {
    all_roots().iter().any(|r| r.id().0 == fs)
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

/// マウントしているファイルシステムの根に sync (書き出し) をたのむ (同じファイルシステムは 1 度。but のほか)。しくじったものを返す
fn sync_roots(but: &[usize]) -> SyncErrors {
    let ids: alloc::collections::BTreeSet<usize> = all_roots().iter().map(|r| r.id().0).collect();
    ids.into_iter().filter(|id| !but.contains(id)).filter_map(|id| Some((id, sync_fs(id).err()?))).collect()
}

/// ファイルシステム id に sync をたのむ。根を持つのは、それを書くあいだだけ (ほかのディスクを書いているあいだに外せるように)
fn sync_fs(id: usize) -> Result<(), i64> {
    let _busy = Syncing::new(id);
    let Some(r) = all_roots().into_iter().find(|r| r.id().0 == id) else { return Ok(()) };
    r.sync().inspect_err(|e| {
        if !r.gone() {
            println!("sync: error {}", e);
        }
    })
}

/// いま書き出している (その根を持っている) ファイルシステム: sync_fs がひとりずつ 1 つ
static SYNCING: Bkl<Vec<usize>> = Bkl::new(Vec::new());

struct Syncing(usize);

impl Syncing {
    fn new(fs: usize) -> Syncing {
        SYNCING.get().push(fs);
        Syncing(fs)
    }
}

impl Drop for Syncing {
    fn drop(&mut self) {
        let l = SYNCING.get();
        if let Some(i) = l.iter().position(|&f| f == self.0) {
            l.swap_remove(i);
        }
        crate::proc::wakeup(&raw const SYNCING as usize);
    }
}

/// ファイルシステム fs の書き出しをしている人が、その根を放すまで待つ (外したあとの片づけ)
pub fn wait_synced(fs: usize) {
    while SYNCING.get().contains(&fs) {
        crate::proc::sleep_io(&raw const SYNCING as usize);
    }
}

/// 電源を切る前に: 書いている途中の人が終わるのを待つ (長くても secs 秒: 答えないディスク)
pub fn wait_writers(secs: u64) {
    let end = crate::timer::ticks() + secs * crate::timer::HZ;
    while !SYNCING.get().is_empty() && crate::timer::ticks() < end {
        let _ = crate::proc::sleep_until(&raw const SYNCING as usize, end);
    }
}

/// sync_all を、書き出しがディスクを眠って待つようにして (fsync、sync、syncfs、RWF_SYNC、reboot: システムコールの
/// いちばん外から。ほかのプロセスはそのあいだも動く。前は書き終わるまで大きなロックを持って回っていた)。
/// しくじったファイルシステムを返す (fsync などは、そのファイルのものならエラーに: sync_error)
pub fn sync_all_wait() -> SyncErrors {
    let sleep = crate::proc::try_current().is_some() && crate::smp::holding();
    crate::vm::sync_shared(sleep, |_| true);
    if sleep && crate::cuts::written(|_| true, false) {
        crate::vm::sync_shared(true, |_| true);
    }
    if sleep { crate::proc::flush_sleepable(|| sync_roots(&[])) } else { sync_roots(&[]) }
}

/// sync(2) のおしまいに (sync_all_wait のあと): どのファイルシステムも、本当の場所まで (Inode::sync_place)。loop の上のものから
pub fn place_all() {
    let ids: Vec<usize> = newest_first().map(|r| r.id().0).collect();
    for id in ids {
        let _busy = Syncing::new(id);
        let Some(r) = all_roots().into_iter().find(|r| r.id().0 == id) else { continue };
        if let Err(e) = r.sync_place()
            && !r.gone()
        {
            println!("sync: error {}", e);
        }
    }
}

/// ino のファイルシステムだけを書いて待つ (ino.sync_alone() のとき。待ちかたは sync_all_wait と同じ): tmpfs や速いディスクの
/// ファイルの fsync が、遅いディスクの書き残しを待たないように。file が Some(datasync) なら、そのファイルの fsync か fdatasync
/// (ほかのファイルの中身は待たない)
pub fn sync_one_wait(ino: &InodeRef, file: Option<bool>) -> Result<(), i64> {
    let sleep = crate::proc::try_current().is_some() && crate::smp::holding();
    let id = ino.id();
    crate::vm::sync_shared(sleep, |f| f == id.0);
    // ほかの人が渡しているとちゅうのもの (このファイルだけの fsync なら、このファイルのものだけ待つ)
    if sleep && crate::cuts::written(|w| w.0 == id.0 && (file.is_none() || w == id), false) {
        crate::vm::sync_shared(true, |f| f == id.0);
    }
    sync_wait(ino, file)
}

/// sync_one_wait の、写しで書いたページはもう書いてあるとき (msync)
pub fn sync_wait(ino: &InodeRef, file: Option<bool>) -> Result<(), i64> {
    let sleep = crate::proc::try_current().is_some() && crate::smp::holding();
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
    FLUSH_WANTED_FAST.store_mb(true);
    crate::smp::defer_wake(flusher_chan());
}

/// 書き出しのスレッドが始めた回と、終えた回の数 (balance_dirty が待つ)
static FLUSH_PASSES: Bkl<(u64, u64)> = Bkl::new((0, 0));

pub fn flush_done_chan() -> usize {
    &FLUSH_PASSES as *const _ as usize
}

/// 書いた人を待たせる長さ (Inode::brake の答え)
pub struct Brake {
    pub ns: u64,
    /// 上限をこえている: 下がるまで
    pub full: bool,
    /// 書き出しがしくじっている (上限をこえていても、下がらないかもしれない)
    pub failing: bool,
    /// いま、だれも書き出していない
    pub idle: bool,
}

/// 書いたのがこのブロックの数までなら、上限をこえていても待たせない (Linux の balance_dirty_pages_ratelimited_flags の 32 KiB)
const FEW: u32 = 8;
/// 待つ前に終わったスレッドの書いたぶん (ファイルシステム, ブロックの数)。次に書いた人のぶんに (Linux の dirty_throttle_leaks: 短い
/// プロセスがたくさん書くだけで、だれも待たないことがないように)
static LEAKS: Bkl<(usize, u32)> = Bkl::new((0, 0));

/// いまのスレッドに、ファイルシステム fs に blocks 書いたので待たせる印をつける (書き出しのスレッドが追いつかないほど
/// 書いた。ext4 の maybe_flush から)。もう書いていない印のあったところに書いただけなら (0)、待たせない。カーネルのスレッドも
pub fn throttle_me(fs: usize, blocks: usize) {
    if let Some(p) = crate::proc::try_current()
        && !p.kthread
        && blocks > 0
    {
        let had = p.dirtied.map_or(0, |(f, n)| if f == fs { n } else { 0 });
        let mut n = had.saturating_add(blocks as u32);
        let leaks = LEAKS.get();
        if n < FEW && leaks.0 == fs {
            let k = leaks.1.min(FEW - n);
            (n, leaks.1) = (n + k, leaks.1 - k);
        }
        p.dirtied = Some((fs, n));
    }
}

/// 同じく、大きなロックなしの書きたし (ExtFs::fast_append) から。待つのは、ユーザーへ戻る前に (entry.rs の throttled)
// [lockless]
pub fn throttle_fast(fs: usize, blocks: usize) {
    let p = crate::proc::current();
    let had = p.dirtied.map_or(0, |(f, n)| if f == fs { n } else { 0 });
    if blocks > 0 {
        p.dirtied = Some((fs, had.saturating_add(blocks as u32)));
    }
}

/// いまのスレッドは、ユーザーへ戻る前に Inode::write_closed_data をする (書きなおして閉じたファイルの中身が、たまりすぎている)
// [lockless]
pub fn write_at_exit(fs: usize, blocks: usize) {
    if let Some(p) = crate::proc::try_current()
        && !p.kthread
    {
        throttle_fast(fs, blocks.max(1));
        p.dirtied_look = 0;
    }
}

/// いまのスレッドは、balance_dirty を見に行くほど書いたか
pub fn throttle_due() -> bool {
    let p = crate::proc::current();
    p.dirtied.is_some_and(|d| d.1 > p.dirtied_look)
}

/// スレッド p が、待つ前に終わる
pub fn throttle_exit(p: &mut crate::proc::Proc) {
    if let Some((fs, n)) = p.dirtied.take() {
        let leaks = LEAKS.get();
        *leaks = (fs, if leaks.0 == fs { leaks.1.saturating_add(n) } else { n });
    }
}

/// 印 (throttle_me) のついたスレッドを眠らせて、書く速さをディスクに合わせる (Linux の balance_dirty_pages。同じく、SIGKILL でだけ
/// やめる)。何も借りていないところ (システムコールの終わりと、長い書きのあいま) から。上限に近づくほど、書いたぶんより長く眠り、上限を
/// こえたら下がるまで。待つのはそこへ書いた人だけで、少しだけ書く人は待たない
pub fn balance_dirty() {
    const MIN: u64 = 10_000_000;
    const MAX: u64 = 200_000_000;
    if !throttle_due() {
        return;
    }
    // 書いたのがそれだけなら、書き出しのスレッドには頼まない
    if let Some((fs, blocks)) = crate::proc::current().dirtied
        && all_roots().into_iter().find(|r| r.id().0 == fs).is_some_and(|r| r.write_closed_data() && r.brake(blocks).is_none())
    {
        crate::proc::current().dirtied = None;
        return;
    }
    if !kick_flusher() {
        return;
    }
    crate::proc::current().dirtied_look = 0;
    // いま書いている回は、印をつけるまでに書いたものを入れていないかもしれない: その次の回
    let target = FLUSH_PASSES.get().0 + 1;
    let mut waited = false;
    while let Some((fs, blocks)) = crate::proc::current().dirtied {
        let brake = |i: &InodeRef| i.brake(blocks);
        let Some(b) = all_roots().iter().find(|r| r.id().0 == fs).and_then(brake) else { break };
        // すこしずつ書くなら、まとめて眠る
        if if b.full { blocks < FEW } else { b.ns < MIN } {
            // (MIN になるころに、また見る。上限に近づけば、すこし早く)
            crate::proc::current().dirtied_look = if b.full { 0 } else { (blocks as u64 * MIN / b.ns.max(1) / 2).min(FEW as u64 * 128) as u32 }.max(blocks);
            return;
        }
        if b.failing && FLUSH_PASSES.get().1 >= target {
            break;
        }
        // 書き出しのスレッドが、ほかのところで止まっていることがある
        if b.full && b.idle && waited {
            let root = all_roots().into_iter().find(|r| r.id().0 == fs);
            root.inspect(|r| r.make_room());
            break;
        }
        let ns = b.ns.clamp(MIN, MAX);
        if crate::proc::as_io(|| crate::proc::sleep_killable_until(if b.full { flush_done_chan() } else { 0 }, crate::timer::ticks_after(ns))).is_err() {
            break;
        }
        kick_flusher();
        waited = true;
        // 眠ったぶんを引いて、のこりはまたいまのたまりぐあいで
        if !b.full {
            let left = blocks.saturating_sub((blocks as u128 * ns as u128 / b.ns as u128) as u32 + 1);
            crate::proc::current().dirtied = Some((fs, left)).filter(|_| left > 0);
        }
    }
    crate::proc::current().dirtied = None;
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
    f != 0 && crate::proc::try_current().is_some_and(|p| p.kthread && (p.pid == f || helper_of(p.pid).is_some()))
}

/// 書き出しのスレッドの手つだい: ルートのディスクのほかに書くファイルシステム (Inode::own_flusher) 1 つを、その回ごとに受けとって書く
/// スレッド (Linux の、ディスクごとの writeback)。遅い USB のメモリを書いているあいだも、ほかのディスクの書き出しが進む。要るときに
/// 作り、ファイルシステムが外れたら、次のもののために使う
struct Helper {
    pid: u32,
    fs: usize,
    /// 頼まれている / 急がないものも (clean_wanted) / いま書いている / いまの回は急がないものも
    todo: bool,
    clean: bool,
    busy: bool,
    clean_now: bool,
}
static HELPERS: Bkl<Vec<Helper>> = Bkl::new(Vec::new());

fn helper_of(pid: u32) -> Option<&'static mut Helper> {
    HELPERS.get().iter_mut().find(|h| h.pid == pid)
}

/// ファイルシステム fs の書き出しを、手つだいのスレッドに頼む。スレッドが作れなければ false
fn hand_over(fs: usize) -> bool {
    let l = HELPERS.get();
    let free = |h: &Helper| !h.busy && !h.todo && !fs_mounted(h.fs);
    let i = match l.iter().position(|h| h.fs == fs).or_else(|| l.iter().position(free)) {
        Some(i) => i,
        None => {
            // (大きなロックを持っているので、一覧に入れるまで走りださない)
            let Some(pid) = crate::proc::kthread(b"flush-disk", helper) else { return false };
            l.push(Helper { pid, fs, todo: false, clean: false, busy: false, clean_now: false });
            l.len() - 1
        }
    };
    let h = &mut l[i];
    (h.fs, h.todo) = (fs, true);
    h.clean |= *CLEAN_NOW.get();
    crate::proc::wakeup(&raw const HELPERS as usize);
    true
}

extern "C" fn helper() -> ! {
    let me = crate::proc::current().pid;
    loop {
        let h = helper_of(me).unwrap();
        if !core::mem::take(&mut h.todo) {
            let _ = crate::proc::sleep_nointr(&raw const HELPERS as usize);
            continue;
        }
        h.busy = true;
        h.clean_now = core::mem::take(&mut h.clean);
        let fs = h.fs;
        counted(|| {
            crate::vm::sync_shared(true, |f| f == fs);
            let _ = crate::proc::flush_sleepable(|| sync_fs(fs));
        });
        helper_of(me).unwrap().busy = false;
        crate::proc::wakeup(flush_done_chan());
    }
}

/// 書き出しのスレッドの 1 回: 手つだいのスレッドに渡せるものは渡して、のこりをここで
fn flush_pass() {
    let mut given: Vec<usize> = all_roots().iter().filter(|r| r.own_flusher()).map(|r| r.id().0).collect();
    given.sort_unstable();
    given.dedup();
    given.retain(|&fs| hand_over(fs));
    crate::vm::sync_shared(true, |fs| !given.contains(&fs));
    let _ = crate::proc::flush_sleepable(|| sync_roots(&given));
}

/// カーネルのスレッドの 1 回ぶん f の、大きなロックを持っていた時間を /proc/bkl の (kernel thread) に (trap.rs の例外 1 つと同じ数え方)
fn counted(f: impl FnOnce()) {
    use crate::smp::{Cause, SWITCHES};
    use core::sync::atomic::Ordering::Relaxed;
    let t0 = crate::smp::timed_now();
    crate::smp::seg_begin(&Cause::Kthread, t0);
    let sw = SWITCHES.load(Relaxed);
    f();
    let slept = SWITCHES.load(Relaxed) != sw;
    let t1 = crate::smp::timed_now();
    crate::smp::account(Cause::Kthread, t1.saturating_sub(t0), slept, t1);
}

/// 書き出しのスレッドに頼む (大きなロックを持って)。いなければ false (呼ぶ側が自分で書く)。書き出しのスレッドの中
/// (sync_shared がファイルに書くときの maybe_flush) からは、頼まずに true (このあとすぐ自分で書く)
pub fn kick_flusher() -> bool {
    let f = FLUSHER.load(core::sync::atomic::Ordering::Relaxed);
    if f == 0 || !crate::smp::holding() {
        return false;
    }
    if in_flusher() {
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
    crate::proc::try_current().filter(|p| p.kthread).and_then(|p| helper_of(p.pid)).map_or(*CLEAN_NOW.get(), |h| h.clean_now)
}
static CLEAN_NOW: Bkl<bool> = Bkl::new(false);

/// 書き出しのスレッド (Linux の jbd2 の kjournald2 と、writeback の flush にあたる)。ext4 の maybe_flush (たまった、
/// 5 秒たった) と idle_sync (暇なとき 1 秒ごと) に頼まれるか、5 秒たつと (Linux のコミットの間隔: 大きなロックなしの
/// pwrite や MAP_SHARED で書いたものも、暇がなくても 5 秒のうちに) flush_pass で書き出す: ディスクを待つあいだは
/// 眠り、大きなロックと ext4 のロックはほかが使う。前は書く人のシステムコールの中と、スケジューラの暇なときのループで、
/// ロックを持ったままディスクを回って待っていた (書く人はそのあいだ止まり、ほかの CPU も大きなロックを待った)
extern "C" fn flusher() -> ! {
    use core::sync::atomic::Ordering::Relaxed;
    loop {
        *FLUSH_WANTED.get() = false;
        FLUSH_WANTED_FAST.store_mb(false);
        *CLEAN_NOW.get() = CLEAN_WANTED.swap(false, Relaxed);
        FLUSH_PASSES.get().0 += 1;
        counted(|| {
            // 手放した人がもういないものを、すこしずつ (書き出しを待たせない)
            if LATER_ANY.load(Relaxed) && !shed_later(left, crate::timer::uptime_ns() + 20_000_000) {
                *FLUSH_WANTED.get() = true;
            }
            flush_pass();
        });
        FLUSH_PASSES.get().1 += 1;
        crate::proc::wakeup(flush_done_chan());
        // 書いているあいだに頼まれていれば、すぐもう 1 回
        if !*FLUSH_WANTED.get() && !FLUSH_WANTED_FAST.load(core::sync::atomic::Ordering::SeqCst) {
            let _ = crate::proc::sleep_until(flusher_chan(), crate::timer::ticks() + 5 * crate::timer::HZ);
        }
    }
}

/// w (たどったあと) のディレクトリの中の名前 c で引いた i が、マウント先なら、かぶせたもの (重ねたものは、いちばん上) の番号と根。
/// 渡るのは、w のあるマウントの子だけ (同じディレクトリを、ほかの bind の下から見ても渡らない: Linux の __lookup_mnt)
fn over(w: &str, c: &str, i: &InodeRef) -> Option<(u32, InodeRef)> {
    let id = i.id();
    let child = |l: &Table, p: usize, rel: &str| {
        // ディレクトリの名前は 1 つだけ。ファイルはリンクがいくつもあるかもしれないので、名前も見る
        let k = l.find(Index::at(id, l[p].id), |m| m.parent == l[p].id && m.at == id && !m.is_top() && (*m.point == *join(rel, c) || i.meta().is_dir()))?;
        let k = l.cover(k, "").unwrap_or(k);
        Some((l[k].id, l[k].root.clone()))
    };
    if !w.starts_with('\0') && !current_mnt().list.borrow().may_cover(id) {
        return None;
    }
    at(w, false, child)?
}

/// w の中の名前 c で引いた i の、渡ったあとの (パス, inode)
pub fn cross_by(w: &str, c: &str, i: InodeRef) -> (String, InodeRef) {
    match over(w, c, &i) {
        // 名前で見えるところからは、名前のまま
        Some((_, root)) if !w.starts_with('\0') => (join(w, c), root),
        Some((id, root)) => (name_of(id, ""), root),
        None => (join(w, c), i),
    }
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
    // 根が名前で見えないところなら、文字の上では、.. を根で止められない
    if simple && root.starts_with('\0') && !path.starts_with('/') && path.split('/').any(|c| c == "..") {
        return false;
    }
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

/// 答えのパスは、つぎに眠るまでのもの (そのあいだにマウントの表は変わらない): 眠るなら、先に Spot::new で
pub fn lookup(cwd: &str, path: &str, follow: bool) -> Result<(String, InodeRef), i64> {
    steady(cwd, 0, step_name, |cwd| lookup_by(cwd, path, follow, |w, i| (w.to_string(), i.clone())))
}

/// lookup の答えを f (たどったパス, inode) で。パスのいらないもの (resolve) は、覚えのパスを写さない。
/// 相対のパスは Linux と同じく cwd (基準のディレクトリ) から先だけを通れればよい: 根からたどって (覚えも根からの
/// もの) cwd より上で EACCES になったときだけ、cwd の inode (許可を見ずに) から 1 つずつたどりなおす (lookup_resolve)
fn lookup_by<T>(cwd: &str, path: &str, follow: bool, f: impl Fn(&str, &InodeRef) -> T) -> Result<T, i64> {
    match lookup_by_root(cwd, path, follow, &f) {
        Err(e) if e == -crate::cred::EACCES && !cwd.is_empty() && !cwd.starts_with('\0') && !deep(cwd) && !path.starts_with('/') => {
            let start = (inode_noperm(cwd)?, cwd.to_string());
            let (w, i) = found(lookup_resolve(start, path, follow, 0, false)?)?;
            Ok(f(&w, &i))
        }
        r => r,
    }
}

/// path (先頭 / なし、たどったあとのもの: cwd や開いているディレクトリのパス) の inode を、通れるかを見ずに (Linux の cwd
/// と開いているディレクトリは、上のディレクトリを通れなくても使える)
pub fn inode_noperm(path: &str) -> Result<InodeRef, i64> {
    let (root, rel) = at(path, false, |l, i, rel| (l[i].root.clone(), String::from(rel))).ok_or(-ENOENT)?;
    crate::proc::io_restart(|| rel.split('/').filter(|c| !c.is_empty()).try_fold(root.clone(), |dir, c| dir.lookup(c)))
}

/// 印つきのパス path (たどったあとのもの) のもの。follow で、さいごがリンクなら、その先
fn lookup_marked(path: &str, follow: bool) -> Result<(String, InodeRef), i64> {
    let i = inode_noperm(path)?;
    if follow
        && i.meta().mode & S_IFMT == S_IFLNK
        && let Some((dir, name)) = path.rsplit_once('/')
    {
        return found(lookup_resolve((inode_noperm(dir)?, dir.into()), name, true, 0, false)?);
    }
    Ok((path.into(), i))
}

/// 根からの覚え (PATHS) を使わない深さ: 覚えは、通ったところをみな持ち、変わったかもみな見る。なので、深いところでは、いまの
/// ディレクトリや開いているディレクトリから、1 つずつたどる (Linux と同じく、そこから先の名前の数だけの仕事になる)
const DEEP: usize = 64;
const DEEP_TEXT: usize = 1024;

fn deep(path: &str) -> bool {
    path.len() > DEEP_TEXT || path.len() > DEEP * 2 && path.bytes().filter(|&b| b == b'/').count() >= DEEP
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
    // 印つき (名前で見えないところ) と深いところなら、持っている inode (マウントがもうなくても)
    if cwd.starts_with('\0') || deep(cwd) {
        let f = crate::proc::current().files();
        return f.cwd_ino.clone().filter(|_| f.cwd() == cwd).map_or_else(|| inode_noperm(cwd), Ok);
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
        let (w, i) = proc_root()?;
        let (w, i) = found(lookup_resolve((i, w), path, follow, 0, false)?)?;
        return Ok(f(&w, &i));
    }
    if path.starts_with('\0') {
        let (w, i) = lookup_marked(path, follow)?;
        return Ok(f(&w, &i));
    }
    // 消したディレクトリと、印のあるディレクトリと、深いところからは、その inode から
    if !path.starts_with('/') && (cwd.starts_with('\0') || deep(cwd) || cwd.ends_with(DELETED) && dead_cwd(cwd).is_some()) {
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
    let common = crate::heap::common();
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
    if keep && t.ok && !deep(&key.path) && t.dirs.iter().all(Pass::valid) && !PATHS_ALL.load(core::sync::atomic::Ordering::Relaxed) && !crate::heap::crowded() {
        if paths_full(cache) {
            // 古いものと、前にいっぱいになったときから引かれなかったものを捨てる (引かれたものは印を消して残す)。
            // あまり減らなければ全部
            PATHS_SWEEPS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            cache.retain(|_, e| core::mem::take(&mut e.used) && e.fresh());
            if cache.len() >= paths_max() / 4 * 3 || PATHS_BYTES.load(core::sync::atomic::Ordering::Relaxed) > paths_bytes() / 4 * 3 {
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
    drop(common);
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
    /// PATHS_BYTES に数えた大きさ
    cost: usize,
}

/// 覚えの大きさの合計のめやす (バイト)。深いところのパスは、文字も、通ったところも長い
static PATHS_BYTES: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

fn paths_bytes() -> usize {
    crate::heap::size() / 16
}

/// もういっぱいか (数か、大きさで)
fn paths_full(cache: &alloc::collections::BTreeMap<PathKey, PathEntry>) -> bool {
    cache.len() >= paths_max() || PATHS_BYTES.load(core::sync::atomic::Ordering::Relaxed) > paths_bytes()
}

impl PathEntry {
    fn new(found: Option<(String, InodeRef)>, dirs: Vec<Pass>, gates: Vec<Gate>) -> PathEntry {
        if let Some((_, i)) = &found {
            *HOLDS.get().entry(i.id()).or_insert(0) += 1;
        }
        // 文字は鍵にも
        let text = found.as_ref().map_or(0, |f| f.0.len()) * 2;
        let cost = 256 + text + core::mem::size_of_val(&dirs[..]) + core::mem::size_of_val(&gates[..]);
        PATHS_BYTES.fetch_add(cost, core::sync::atomic::Ordering::Relaxed);
        PathEntry { found, used: false, dirs, gates, checked: CHANGES.load(core::sync::atomic::Ordering::Acquire), abs: false, cost }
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
        PATHS_BYTES.fetch_sub(self.cost, core::sync::atomic::Ordering::Relaxed);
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
    gen_bump(dir, ATTR);
    crate::statc::epoch_bump();
}

/// ディレクトリ dir の中の名前 name が変わった (作る・消す・名前を変える・リンク): dir で name を引いたパスの覚え
/// (その下のものも) だけが古い。ほかの名前の覚えは残る (Linux の dcache も名前ごと)
pub fn name_changed(dir: (usize, u64), name: &str) {
    PATHS_INVAL.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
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
    if deep(full) || !ino.path_cacheable() || crate::heap::crowded() || PATHS_ALL.load(core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let cache = PATHS.get();
    let Some(cut) = full.rfind('/') else { return };
    let mnt = current_mnt().id;
    let full_up = paths_full(cache);
    let Some(pe) = cache.get_mut(PathKeyRef::new(mnt, &full[..cut], true).key()) else { return };
    if !pe.found.as_ref().is_some_and(|(_, p)| p.id() == parent.id()) || !pe.fresh() || full_up {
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
    let mut v = Vec::new();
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
    if !path.is_empty() && (!simple(path) || dir_path.starts_with('\0') || deep(dir_path)) {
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

/// f (名前 from のディレクトリからたどるもの。key はその inode で、0 なら名前だけ) のあいだに眠って、from の名前か答えの名前 (name) が
/// 変わったか、マウントの表が変わっていたら、たどりなおす: 前の名前は、ほかのものや、かぶせたものを指すかもしれない (Linux の rename_lock と
/// mount_lock の版)。はじめるところは、マウントとその中の場所で覚えておく。きりがなければ EAGAIN
fn steady<T>(from: &str, key: u64, name: fn(&T) -> &str, mut f: impl FnMut(&str) -> Result<T, i64>) -> Result<T, i64> {
    const TRIES: usize = 64;
    const EAGAIN: i64 = 11;
    let tables = || TABLES_VER.load(core::sync::atomic::Ordering::Relaxed);
    let mut from = alloc::borrow::Cow::Borrowed(from);
    for _ in 0..TRIES {
        let vers = (mounts_ver(), tables());
        let seat = |s: &str| at(s, false, |l, i, rel| (l[i].id, rel.len()));
        let held = if key != 0 { seat(&from) } else { None };
        let r = f(&from);
        if mounts_ver() == vers.0 {
            return r;
        }
        let names = tables() == vers.1;
        let same = |p: &str| RENAMES.get().missed(p, vers.0);
        if names && same(&from) && r.as_ref().map_or(true, |t| same(name(t))) {
            return r;
        }
        if let Some((id, len)) = held.or_else(|| if names { seat(&from) } else { None }) {
            let rel = &from[from.len() - len..];
            let new = with_mount(id, crate::proc::mnt_id(), |m, _| RENAMES.get().replay(m, rel, key, vers.0)).flatten();
            from = name_of(id, new.as_deref().unwrap_or(rel)).into();
        }
    }
    Err(-EAGAIN)
}

/// path (start があればそこからの相対、なければルートから) をたどる
/// t: 答えを覚えてよいか (だめなら ok を false に) と、通ったディレクトリ (lookup の PATHS)、そのうちだれでもは通れないもの
/// ディスクは、たどるのをやめて何も持たずに待つ (proc::io_restart)
fn walk(start: Option<(InodeRef, String)>, path: String, follow: bool, t: &mut Trace) -> Result<(String, InodeRef), i64> {
    // 覚え (PATHS) になかったもの。vfs:lookup との回数の差が、覚えから答えた数
    let _p = crate::debug::span("vfs:walk");
    let (ok, abs) = (t.ok, t.abs);
    let had = (t.dirs.len(), t.gates.len(), t.prefixes.len());
    let (ino, name) = start.unzip();
    steady(name.as_deref().unwrap_or(""), ino.as_ref().map_or(0, |i| ino_key(i.id())), step_name, |from| {
        crate::proc::io_restart(|| {
            (t.ok, t.abs) = (ok, abs);
            t.dirs.truncate(had.0);
            t.gates.truncate(had.1);
            t.prefixes.truncate(had.2);
            walk_once(ino.clone().map(|i| (i, from.into())), path.clone(), follow, t)
        })
    })
}

fn walk_once(mut start: Option<(InodeRef, String)>, mut path: String, follow: bool, t: &mut Trace) -> Result<(String, InodeRef), i64> {
    let cred = crate::cred::current();
    // ルートからリンクをたどらずに来たあいだだけ、途中のディレクトリを t.prefixes に (覚えてよいもの)
    let mut direct = start.is_none();
    // リンクは 40 こまで (Linux の MAXSYMLINKS)
    'restart: for _ in 0..=40 {
        let this = core::mem::take(&mut path);
        let comps: Vec<&str> = this.split('/').filter(|c| !c.is_empty()).collect();
        let (mut cur, mut walked) = start.take().unwrap_or_else(|| (root(), String::new()));
        // いまのディレクトリの属性 (次の要素の分は、たどったときに読んだものを使う)
        let mut m = cur.meta();
        t.ok &= cur.path_cacheable();
        for (i, &c) in comps.iter().enumerate() {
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
            let next = cur.lookup(c).map_err(|e| crate::why::at(e, &walked, c))?;
            let next = over(&walked, c, &next).map_or(next, |(_, root)| root);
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
                if !simple(&rest) || up && (!t.ok || crate::proc::chrooted()) || target.starts_with('/') && crate::proc::far_root() {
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
            if direct && t.ok && !last && nm.is_dir() && t.dirs.len() <= DEEP && walked.len() <= DEEP_TEXT {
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
        return Ok(root());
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
    if path.is_empty() || path.starts_with('/') || dir_path.starts_with('\0') || deep(dir_path) || !dir.path_cacheable() || PATHS_ALL.load(core::sync::atomic::Ordering::Relaxed) {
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
    let full = p.full();
    Ok((p.dir, p.name, full))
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
/// があったか。最後の名前を引くのも、. と .. と / をどうするかもシステムコールごとに
pub struct Parent {
    pub dir: InodeRef,
    pub name: String,
    pub last: Last,
    pub slash: bool,
    /// 親のところ: 名前を引いたり作ったりして眠るあいだに、マウントの表が変わっても、親のマウントのまま
    at: Spot,
    /// 親が消したディレクトリ (開いたまま rmdir されたもの) で、名前を引けば ENOENT (Linux の IS_DEADDIR)。
    /// 名前を引くところで alive を見る (rename は . .. / の EBUSY と EXDEV をそれより先に見る)
    pub dead: bool,
}

impl Parent {
    /// 作るもののパス (先頭 / なし)。眠ったあとは、聞きなおすこと
    pub fn full(&self) -> String {
        join_rel(&self.at.here(), &self.name)
    }

    /// 親のパス (先頭 / なし)
    pub fn home(&self) -> String {
        self.at.here().into_owned()
    }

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
        let (w, r) = proc_root()?;
        return Ok(Parent { dir: r, name: String::new(), last: Last::Root, slash: false, at: Spot::new(w), dead: false });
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
    let at = Spot::new(dw);
    let m = dir.meta();
    if !m.is_dir() {
        return Err(-ENOTDIR);
    }
    crate::cred::current().check(&m, crate::cred::X)?;
    // 消したディレクトリ (開いたまま rmdir されたもの) の中の名前は、引くところで ENOENT (Linux の IS_DEADDIR。alive)
    let dead = last == Last::Norm && m.nlink == 0;
    Ok(Parent { dir, name: name.to_string(), last, slash, at, dead })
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

/// たどっているところ: (パス (先頭 / なし), inode)
type Step = (String, InodeRef);

fn step_name(s: &Step) -> &str {
    &s.0
}

impl Resolved {
    /// 着いたところの名前 (ないなら、その親の)
    fn name(&self) -> &str {
        match self {
            Resolved::Found(p, _) | Resolved::Missing(_, p, _) => p,
        }
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { alloc::format!("{}/{}", dir, name) }
}

/// プロセスのルート (chroot。なければ名前空間のルート)。failfs の根は通れない (EOPNOTSUPP)
fn proc_root() -> Result<Step, i64> {
    let f = crate::proc::current().files();
    let r = f.root();
    if r.is_empty() {
        return Ok((r, root()));
    }
    if r == FAILFS {
        return Err(-EOPNOTSUPP);
    }
    let i = f.root_ino.clone().map_or_else(|| inode_noperm(&r), Ok)?;
    Ok((r, i))
}

/// たどってきた段の名前。深いところでも、段ごとに長いパスを持たない (持つと、深さの 2 乗のメモリがいる)
enum Name {
    /// パス (先頭 / なし)
    Is(String),
    /// 1 つ前の段の中の名前
    In(String),
    /// (マウント, その中のパス) の、パスのはじめの何バイトか (chain)
    Cut(Rc<(u32, String)>, usize),
}

/// たどってきた段 (はじめがいちばん下)
type Steps = Vec<(Name, InodeRef)>;

/// いちばん上の段のパス
fn top(s: &Steps) -> String {
    let k = s.iter().rposition(|r| !matches!(r.0, Name::In(_))).unwrap_or(0);
    let mut w = String::new();
    for (name, _) in &s[k..] {
        match name {
            Name::Is(n) => w.push_str(n),
            Name::Cut(leg, n) => w = name_of(leg.0, &leg.1[..*n]),
            Name::In(n) => {
                if !w.is_empty() {
                    w.push('/');
                }
                w.push_str(n);
            }
        }
    }
    w
}

/// マウント id の中の rel (その inode が i) に、かぶせたものがあれば、いちばん上の (番号, 根)
fn above(id: u32, rel: &str, i: &InodeRef) -> Option<(u32, InodeRef)> {
    at(&home::mark(id, ""), false, |l, m, _| {
        l.find(Index::at(i.id(), id), |m| m.parent == id && m.at == i.id() && !m.is_top())?;
        l.cover(m, rel).map(|k| (l[k].id, l[k].root.clone()))
    })?
}

/// ディレクトリ low と、その上のディレクトリをみな。いちばん上はプロセスのルート (ルートの外なら (chroot の前に開いたもの)、マウントの
/// 木のいちばん上)。マウントの根の上は、親のマウントのマウント先の上。のぼった先に、あとからかぶせたものがあれば、それ (Linux の
/// follow_dotdot と step_into)
fn chain(low: Step) -> Result<Steps, i64> {
    let f = crate::proc::current().files();
    // failfs の根なら、どのパスも根の外
    let stop = Some(f.root_spot()).filter(|s| s.mnt() != 0).map(|s| (s.mnt(), String::from(s.rel())));
    // 下から: (マウント, その根, 中のパスのはじめ, 終わり)
    let legs = at(&low.0, false, |l, i, rel| {
        let (mut i, mut rel) = (i, String::from(rel));
        let mut legs = Vec::new();
        loop {
            let base = stop.as_ref().filter(|s| s.0 == l[i].id && under(&rel, &s.1)).map(|s| s.1.len());
            let done = base.is_some();
            legs.push((l[i].id, l[i].root.clone(), base.unwrap_or(0), rel));
            match l.upper(i) {
                Some(p) if !done => (i, rel) = (p, String::from(&*l[i].point)),
                _ => return legs,
            }
        }
    });
    let Some(legs) = legs else { return Ok(alloc::vec![(Name::Is(low.0), low.1)]) };
    let mut out = Steps::new();
    for (id, root, base, rel) in legs.into_iter().rev() {
        // 前のマウントのさいごは、このマウントの根がかぶさっているところ
        out.pop();
        let (leg, mut cur, mut end) = (Rc::new((id, rel)), root, 0);
        let mut push = |end: usize, i: &InodeRef| {
            out.push(match above(id, &leg.1[..end], i) {
                Some((k, root)) => (Name::Is(name_of(k, "")), root),
                None => (Name::Cut(leg.clone(), end), i.clone()),
            });
        };
        if base == 0 {
            push(0, &cur);
        }
        for c in leg.1.split('/').filter(|c| !c.is_empty()) {
            end += c.len() + (end != 0) as usize;
            // さいごのもの (low とマウント先) は引かない (消したものかもしれない)
            if end != leg.1.len() {
                cur = cur.lookup(c)?;
            }
            if end >= base {
                push(end, &cur);
            }
        }
    }
    out.pop();
    out.push((Name::Is(low.0), low.1));
    Ok(out)
}

/// 開いているディレクトリ dir (パス path) の .. (getdents が見せるもの)
pub fn dotdot(path: &str, dir: &InodeRef) -> InodeRef {
    let low = (String::from(path.trim_matches('/')), dir.clone());
    let up = crate::proc::io_restart(|| chain(low.clone())).ok().and_then(|s| s.into_iter().rev().nth(1).map(|s| s.1));
    up.unwrap_or_else(|| dir.clone())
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
    steady(start.1.trim_matches('/'), ino_key(start.0.id()), Resolved::name, |from| crate::proc::io_restart(|| resolve_once((start.0.clone(), from.into()), path, follow, resolve, creat, excl)))
}

fn resolve_once(start: (InodeRef, String), path: &str, follow: bool, resolve: u64, creat: bool, excl: bool) -> Result<Resolved, i64> {
    let beneath = resolve & RESOLVE_BENEATH != 0;
    let in_root = resolve & RESOLVE_IN_ROOT != 0;
    let no_xdev = resolve & RESOLVE_NO_XDEV != 0;
    let no_symlinks = resolve & RESOLVE_NO_SYMLINKS != 0;
    let no_magic = no_symlinks || resolve & RESOLVE_NO_MAGICLINKS != 0;
    let cred = crate::cred::current();
    let start = (Name::Is(start.1), start.0);
    // NO_XDEV: a から b へ、マウントをまたぐか
    let xdev = |a: &str, b: &str| no_xdev && mount_of(a).0 != mount_of(b).0;
    // name/ はディレクトリでなければならない (リンクならたどる)。最後のリンクの中身が / で終わるときも
    let mut must_dir = path.ends_with('/');
    let mut follow = follow || must_dir;
    // stack[0] がいちばん下: BENEATH と IN_ROOT なら start (その下には出ない)。ほかは、はじめは start で、.. で上に
    // 行くときにルートからの並び (chain) にかえる (at_root: いちばん下がもうルート)
    let mut at_root = false;
    let mut stack: Steps = if path.starts_with('/') {
        if beneath {
            return Err(-EXDEV);
        }
        if in_root {
            alloc::vec![start]
        } else {
            at_root = true;
            let (w, i) = proc_root()?;
            alloc::vec![(Name::Is(w), i)]
        }
    } else {
        alloc::vec![start]
    };
    let mut todo: alloc::collections::VecDeque<String> = path.split('/').filter(|c| !c.is_empty()).map(String::from).collect();
    let mut links = 0;
    // いまいるところ (stack のいちばん上)
    let (mut w, mut cur) = (top(&stack), stack[stack.len() - 1].1.clone());
    while let Some(c) = todo.pop_front() {
        let m = cur.meta();
        if !m.is_dir() {
            return Err(crate::why::at(-ENOTDIR, &top(&stack), ""));
        }
        // ディレクトリを通るには x が要る (. と .. も。Linux と同じ)
        may(&cur, &m, cred, crate::cred::X).map_err(|e| crate::why::at(e, &top(&stack), ""))?;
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
                stack = chain((w.clone(), cur.clone()))?;
                if stack.len() == 1 {
                    continue;
                }
            }
            stack.pop();
            cur = stack[stack.len() - 1].1.clone();
            // つぎも .. なら、名前はまだ作らない (深いところでは長い)
            if !no_xdev && stack.len() > 1 && todo.front().is_some_and(|c| c == "..") {
                continue;
            }
            let from = core::mem::replace(&mut w, top(&stack));
            if xdev(&from, &w) {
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
        // 渡ったら、名前で見えるところからは、名前のまま (cross_by と同じ)
        let (name, next) = match over(&w, &c, &raw) {
            Some(_) if no_xdev => return Err(-EXDEV),
            Some((id, root)) if w.starts_with('\0') => (Some(name_of(id, "")), root),
            Some((_, root)) => (None, root),
            None => (None, raw),
        };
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
                if beneath || in_root || (no_xdev && ino.id().0 != cur.id().0) || xdev(&w, &p) {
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
                (w, cur) = (p.clone(), ino.clone());
                stack = alloc::vec![(Name::Is(p), ino)];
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
                if in_root {
                    stack.truncate(1);
                } else {
                    let (r, i) = proc_root()?;
                    stack = alloc::vec![(Name::Is(r), i)];
                    at_root = true;
                }
                let from = core::mem::replace(&mut w, top(&stack));
                cur = stack[stack.len() - 1].1.clone();
                if xdev(&from, &w) {
                    return Err(-EXDEV);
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
        cur = next.clone();
        match name {
            Some(n) => {
                w = n.clone();
                stack.push((Name::Is(n), next));
            }
            None => {
                if !w.is_empty() {
                    w.push('/');
                }
                w.push_str(&c);
                stack.push((Name::In(c), next));
            }
        }
    }
    if must_dir && !cur.meta().is_dir() {
        return Err(-ENOTDIR);
    }
    Ok(Resolved::Found(w, cur))
}

/// なければディレクトリを作りながら path をたどる (起動時用)
pub fn mkdir_p(path: &str, mode: u32) -> Result<InodeRef, i64> {
    let (mut w, mut cur) = (String::new(), root());
    for c in path.split('/').filter(|c| !c.is_empty()) {
        (w, cur) = match cur.lookup(c) {
            Ok(n) => cross_by(&w, c, n),
            // ないときだけ (読めないディスクに、同じ名前をもう 1 つ足さない)
            Err(e) if e == -ENOENT => (join(&w, c), cur.create(c, S_IFDIR | mode, NewNode::Dir)?),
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
        /// inode id がなくなったのを待つ人がいるか
        fn wants_gone(&self, _id: (usize, u64)) -> bool {
            false
        }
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
    struct Later(alloc::collections::BTreeMap<(usize, u64), (InodeRef, usize)>);
    // 入れるのと取りだすのは大きなロックの中だけで、ロックなしの側は id を見て数を足すだけ (Rc の数は変えない)
    unsafe impl Send for Later {}
    static GONE_LATER: crate::spinlock::SpinLock<Later> = crate::spinlock::SpinLock::new(Later(alloc::collections::BTreeMap::new()));
    /// GONE_LATER の長さ (0 なら開く・閉じるで見ない)
    static GONE_PENDING: AtomicUsize = AtomicUsize::new(0);

    /// ファイルが消えた (リンクが 0): 開いている口がなければいま gone、あれば最後の口を閉じたとき (node_closed)。その inode を見張る人が
    /// いなければ、開いているもの (機械じゅうの) を見て回らない: あとから見張ったら watched
    pub fn gone_when_closed(ino: &InodeRef) {
        if wants_gone(ino.id()) && !gone_at_close(ino) {
            gone(ino);
        }
    }

    fn wants_gone(id: (usize, u64)) -> bool {
        NOTIFY.val().wants_gone(id) || FAN.val().wants_gone(id)
    }

    /// inode を見張りはじめた: もう名前がなければ (/proc/PID/fd から見張った)、最後の口を閉じたときに gone
    pub fn watched(ino: &InodeRef) {
        let m = ino.meta();
        if m.nlink == 0 && !m.is_dir() && !GONE_LATER.lock().0.contains_key(&ino.id()) {
            gone_at_close(ino);
        }
    }

    /// 開いている口があれば、最後のものを閉じたときに gone (なければ false)
    fn gone_at_close(ino: &InodeRef) -> bool {
        let id = ino.id();
        // 開いたファイル (dup や fork で同じものがいくつもの fd にあっても 1 つ)
        let mut seen: alloc::vec::Vec<*const crate::file::OpenFile> = alloc::vec::Vec::new();
        crate::proc::each_open_file(|of| {
            if of.node().is_some_and(|(i, _)| i.id() == id) {
                seen.push(of);
            }
        });
        crate::sort::heap(&mut seen);
        seen.dedup();
        if seen.is_empty() {
            return false;
        }
        if GONE_LATER.lock().0.insert(id, (ino.clone(), seen.len())).is_none() {
            GONE_PENDING.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        true
    }

    /// 消えるのを待っている inode を開いた (/proc/PID/fd からなど)
    pub fn node_opened(ino: &InodeRef) {
        if GONE_PENDING.load(core::sync::atomic::Ordering::Relaxed) == 0 {
            return;
        }
        if let Some(e) = GONE_LATER.lock().0.get_mut(&ino.id()) {
            e.1 += 1;
        }
    }

    /// 口を閉じた (OpenFile を捨てた): 消えるのを待っている inode の最後の口なら gone
    pub fn node_closed(ino: &InodeRef) {
        if GONE_PENDING.load(core::sync::atomic::Ordering::Relaxed) == 0 {
            return;
        }
        let mut later = GONE_LATER.lock();
        let id = ino.id();
        let Some(e) = later.0.get_mut(&id) else { return };
        e.1 -= 1;
        if e.1 == 0
            && let Some((i, _)) = later.0.remove(&id)
        {
            GONE_PENDING.fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
            drop(later);
            // (O_TMPFILE のものは、あとから名前がついたかもしれない)
            if i.meta().nlink == 0 {
                gone(&i);
            }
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

    /// at の ino を開いた口が、中身の前の許しを聞くか (開くときに決める: Linux の FMODE_FSNOTIFY_HSM)。待つ人がいなければ、名前も
    /// 見ない (大きなロックなしの open から)
    pub fn pre_watched(at: &crate::home::Spot, ino: &InodeRef) -> bool {
        PRE_WATCHED.load(core::sync::atomic::Ordering::Relaxed) != 0 && FAN.val().pre_watched(&at.here(), ino)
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
