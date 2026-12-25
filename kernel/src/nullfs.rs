// nullfs (Linux 7.0 から。fs/nullfs.c): ずっとからっぽで、なにも作れないディレクトリ 1 つだけのファイルシステム。
// からっぽのマウントの namespace (clone3 の CLONE_EMPTY_MNTNS と unshare の UNSHARE_EMPTY_MNTNS) の根。Linux では起動の
// ときの根のいちばん下にもあるが、aios の起動のときの根はその上のもの (ルートのディスク) だけを持つ
//
// ファイルシステムは 1 つだけで、みなで分ける (st_dev と inode はどの namespace でも同じ)。だから、なにも変えられず、読んでも
// atime は変わらず、ロック (ENOLCK) と見はり (inotify と fanotify: EINVAL) も置けない: ほかの namespace へ伝わる道になる。
// mount(2) では作れない (/proc/filesystems にもない: Linux の SB_NOUSER)
use crate::cell::Bkl;
use crate::vfs::*;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::any::Any;

const NULL_FS_MAGIC: u64 = 0x4e55_4c4c;

pub struct NullDir {
    fs: usize,
    /// 作った時刻 (はじめて使ったとき。4 つの時刻はみなこれ)
    born: u64,
}

static ROOT: Bkl<Option<InodeRef>> = Bkl::new(None);

/// その 1 つの根
pub fn root() -> InodeRef {
    ROOT.get().get_or_insert_with(|| Rc::new(NullDir { fs: new_fs_id(), born: crate::timer::epoch_ns() })).clone()
}

/// i は nullfs のものか (ロックと見はりを断る)
pub fn is(i: &InodeRef) -> bool {
    i.as_any().is::<NullDir>()
}

impl Inode for NullDir {
    fn id(&self) -> (usize, u64) {
        (self.fs, 1)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn meta(&self) -> Meta {
        Meta { ino: 1, mode: S_IFDIR | 0o555, nlink: 2, uid: 0, gid: 0, size: 0, rdev: 0, blocks: 0, mtime: self.born, ctime: self.born, atime: self.born, btime: None }
    }

    fn read_at(&self, _: usize, _: &mut [u8]) -> Result<usize, i64> {
        Err(-EISDIR)
    }

    fn write_at(&self, _: usize, _: &[u8]) -> Result<usize, i64> {
        Err(-EISDIR)
    }

    fn truncate(&self, _: usize) -> Result<(), i64> {
        Err(-EISDIR)
    }

    fn readlink(&self) -> Result<String, i64> {
        Err(crate::why::inval())
    }

    fn lookup(&self, _: &str) -> Result<InodeRef, i64> {
        Err(-ENOENT)
    }

    fn readdir(&self) -> Result<Vec<DirEntry>, i64> {
        Ok(Vec::new())
    }

    /// 作るのは、許しを見る前に ENOENT (empty_dir_lookup は「ない」を覚えずに ERR_PTR(-ENOENT))
    fn no_new(&self) -> Result<(), i64> {
        Err(-ENOENT)
    }

    fn immutable(&self) -> bool {
        true
    }

    fn create(&self, _: &str, _: u32, _: NewNode) -> Result<InodeRef, i64> {
        Err(-ENOENT)
    }

    fn link(&self, _: &str, _: &InodeRef) -> Result<(), i64> {
        Err(-ENOENT)
    }

    fn unlink(&self, _: &str, _: bool) -> Result<(), i64> {
        Err(-ENOENT)
    }

    fn rename(&self, _: &str, _: &InodeRef, _: &str) -> Result<(), i64> {
        Err(-ENOENT)
    }

    fn listxattr(&self) -> Result<Vec<String>, i64> {
        Err(-EOPNOTSUPP)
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

    fn sync_alone(&self) -> bool {
        true
    }

    fn statfs(&self) -> [u8; 120] {
        crate::tmpfs::statfs_bytes(NULL_FS_MAGIC, 4096, 0, 0, 0, 0)
    }
}
