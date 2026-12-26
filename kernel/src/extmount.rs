// ルートのほかの ext4 (mount -t ext4 DEV DIR。Linux の ext4_fs_type、ext3、ext2 の get_tree_bdev)
//
// ルートのもの (ExtFs::mount) と同じ ExtFs を、べつの区画に。ロックもほかの ext4 と同じもの 1 つで、大きなロックなしの作る・消す・開く・
// stat (fastdir.rs) も、ルートと同じに。
// 使う人がいなくなったら (ExtInode::unmounted)、みな書いて、きれいに止めた印をつけ、区画のひとりじめを外す (reap)。ExtFs の数を持つものは、
// そのときまで OTHERS にもう 1 つあるので、最後の 1 つを手放すのは、いつも reap (ext4 のロックをひとりで持って、大きなロックの中)
use super::*;
use crate::block::{self, FsDisk};

/// 読めなかった、書けなかった (mount は EIO。ほかは EINVAL か EUCLEAN)
pub(super) const READ_ERROR: &str = "read error";
pub(super) const WRITE_ERROR: &str = "write error";
pub(super) const BAD_ROOT: &str = "corrupt root inode, run e2fsck";
pub(super) const NO_ACCESS: &str = "write access unavailable, cannot proceed (try mounting with noload)";

/// ルートのほかの ext4。Rc の数と同じく、変えるのは ext4 のロックをひとりで持って (others)、見るのはいっしょに持っても (by_id)
struct Others(core::cell::UnsafeCell<Vec<Rc<ExtFs>>>);
// SAFETY: さわるのは others (ext4 のロックをひとりで持つものだけ) と by_id (持つもの) から
unsafe impl Sync for Others {}
static OTHERS: Others = Others(core::cell::UnsafeCell::new(Vec::new()));

/// OTHERS。眠るところをまたいで持たない
#[allow(clippy::mut_from_ref)]
pub(super) fn others(_: &crate::smp::FsGuard) -> &mut Vec<Rc<ExtFs>> {
    debug_assert!(crate::smp::fs_owned_here());
    // SAFETY: ext4 のロックをひとりで持っているあいだだけ
    unsafe { &mut *OTHERS.0.get() }
}

/// マウントしている、番号 fs の ext4
// [lockless]
pub(super) fn by_id(_: &crate::smp::FsGuard, fs: usize) -> Option<&Rc<ExtFs>> {
    // SAFETY: ext4 のロックを持っているあいだは、だれも変えない
    ROOT_FS.get().filter(|r| r.fs == fs).or_else(|| unsafe { &*OTHERS.0.get() }.iter().find(|f| f.fs == fs))
}

/// 使う人のいなくなったもの (ExtFs::dead) で、途中で持っていた人も手放したものを捨てる
pub(super) fn reap() {
    let e = fs_lock();
    others(&e).retain(|fs| !fs.dead.load(Ordering::Relaxed) || Rc::strong_count(fs) > 1);
}

/// こわれを見つけたら (s_errors と errors=)
const ERRORS_CONTINUE: u16 = 1;
const ERRORS_RO: u16 = 2;

/// スーパーブロックの s_errors。panic (3) のものは、もう書かせないだけ: ディスク 1 つのこわれで機械を止めない
pub(super) fn errors_of(sb: &[u8]) -> u16 {
    if matches!(u16_at(sb, 0x3c), 2 | 3) { ERRORS_RO } else { ERRORS_CONTINUE }
}

/// オプション
#[derive(Default)]
struct Opts {
    noload: bool,
    errors: Option<u16>,
}

impl Opts {
    /// 知らないものは EINVAL。速さのためのもの (HINTS) は、見るだけ。aios と同じことしかしないもの (data=ordered) も
    fn parse(data: &str) -> Result<Opts, i64> {
        const HINTS: [&str; 18] = [
            "delalloc", "nodelalloc", "barrier", "nobarrier", "user_xattr", "noacl", "nodiscard", "auto_da_alloc", "noauto_da_alloc", "init_itable", "noinit_itable",
            "inode_readahead_blks", "stripe", "max_batch_time", "min_batch_time", "journal_ioprio", "block_validity", "i_version",
        ];
        let mut o = Opts::default();
        for kv in data.split(',').filter(|s| !s.is_empty()) {
            let (k, v) = kv.split_once('=').map_or((kv, None), |(k, v)| (k, Some(v)));
            match (k, v) {
                ("noload" | "norecovery", None) => o.noload = true,
                ("errors", Some("continue")) => o.errors = Some(ERRORS_CONTINUE),
                ("errors", Some("remount-ro" | "panic")) => o.errors = Some(ERRORS_RO),
                ("data", Some("ordered")) => {}
                // 書き出しはいつも 5 秒ごと: それより長く待ってよいというもの (0 はふつうの 5 秒)
                ("commit", Some(n)) if n.parse::<u32>().is_ok_and(|n| n == 0 || n >= 5) => {}
                _ if HINTS.contains(&k) => {}
                _ => {
                    println!("ext4: Unknown parameter '{}'", k);
                    return Err(crate::why::inval());
                }
            }
        }
        Ok(o)
    }
}

/// 種類の名前ごとの、あってよい機能 (Linux の ext2_feature_set_ok と ext3_feature_set_ok)。ext4 はみな
fn fits(kind: &str, sb: &[u8]) -> bool {
    let (compat, incompat, ro) = (u32_at(sb, 92), u32_at(sb, 96), u32_at(sb, 100));
    let old = ro & !(RO_SPARSE_SUPER | RO_LARGE_FILE | 4) == 0;
    match kind {
        "ext2" => old && incompat & !INCOMPAT_FILETYPE == 0,
        "ext3" => old && incompat & !(INCOMPAT_FILETYPE | INCOMPAT_RECOVER) == 0 && compat & COMPAT_HAS_JOURNAL != 0,
        _ => true,
    }
}

/// mount -t KIND DEV DIR: 装置は lookup_bdev で。ext4 でなければ EINVAL、読めなければ EIO、書けない装置を書けるようには EACCES、もう
/// マウントしていればそれを (ro と rw のちがいでは EBUSY)、だれかがひとりじめしていれば EBUSY、こわれていれば EUCLEAN
pub fn mount_dev(kind: &'static str, source: Option<&str>, data: &str, ro: bool) -> Result<InodeRef, i64> {
    const EBUSY: i64 = 16;
    const EBADMSG: i64 = 74;
    let o = Opts::parse(data)?;
    let bd = crate::sysfile::lookup_bdev(source.ok_or_else(crate::why::inval)?)?;
    let find = || {
        reap();
        let e = fs_lock();
        ROOT_FS.get().into_iter().chain(others(&e).iter()).find(|fs| block::dev_of_part(&fs.disk) == bd).cloned()
    };
    if crate::vfs::still_mounted(&|| find().map(|fs| fs.fs))? {
        let fs = find().ok_or(-EBUSY)?;
        let _e = fs_lock();
        return if crate::vfs::sb_ro(fs.fs) != ro { Err(-EBUSY) } else { Ok(ExtInode::make(&fs, ROOT_INO)) };
    }
    let disk = FsDisk::open(bd, ro)?;
    let (name, still) = (block::part_name(&disk), ro && o.noload || block::read_only(&disk));
    let fs = ExtFs::open(disk, &|| FsDisk::open(bd, ro).ok(), &Want { kind, still, noload: o.noload, rw: !ro }).map_err(|e| {
        println!("ext4 ({}): {}", name, e);
        match e {
            READ_ERROR | WRITE_ERROR => -EIO,
            NO_ACCESS => -EROFS,
            "superblock checksum does not match" => -EBADMSG,
            "group descriptors corrupted" | "metadata blocks overlap" | "bad inode count" | BAD_ROOT => -EUCLEAN,
            _ => crate::why::inval(),
        }
    })?;
    if let Some(v) = o.errors {
        fs.errors.store(v, Ordering::Relaxed);
    }
    fs.show_opts(o.noload);
    crate::vfs::set_sb_ro(fs.fs, ro || fs.ro);
    let e = fs_lock();
    let root = ExtInode::make(&fs, ROOT_INO);
    others(&e).push(fs);
    Ok(root)
}

/// どう開くか (ExtFs::open)
pub(super) struct Want {
    pub kind: &'static str,
    /// 何も書かない (読むだけの装置か、読むだけの noload)
    pub still: bool,
    /// ジャーナルの再生がいるものは、再生しないで読む。書けるマウントなら断る
    pub noload: bool,
    /// 書けるマウント
    pub rw: bool,
}

impl Want {
    /// ルート (書けないものなら、読むだけに)
    pub const ROOT: Want = Want { kind: "ext4", still: false, noload: false, rw: false };

    /// この機能のものを開いてよいか
    pub fn check(&self, sb: &[u8], strange: bool) -> Result<(), &'static str> {
        if !fits(self.kind, sb) {
            return Err("features of a newer file system type");
        }
        if self.rw && strange {
            return Err("couldn't mount RDWR because of unsupported optional features");
        }
        match u32_at(sb, 96) & INCOMPAT_RECOVER != 0 {
            true if self.rw && self.noload => Err("required journal recovery suppressed and not mounted read-only"),
            true if self.still && !self.noload => Err(NO_ACCESS),
            _ => Ok(()),
        }
    }
}

impl ExtFs {
    /// mountinfo に見せるオプション (Linux の _ext4_show_options: スーパーブロックの既定とちがうもの)
    fn show_opts(&self, noload: bool) {
        let mut s = String::new();
        let sb = errors_of(&self.sb.borrow());
        match self.errors.load(Ordering::Relaxed) {
            e if e == sb => {}
            ERRORS_RO => s += ",errors=remount-ro",
            _ => s += ",errors=continue",
        }
        if noload {
            s += ",norecovery";
        }
        crate::vfs::set_fs_opts(self.fs, s);
    }

    /// remount のオプション (変えられるのは errors= だけ)
    pub(super) fn reconfigure(&self, data: &str) -> Result<(), i64> {
        let o = Opts::parse(data)?;
        let _e = fs_lock();
        if let Some(v) = o.errors {
            self.errors.store(v, Ordering::Relaxed);
            self.show_opts(self.ro && crate::vfs::fs_opts(self.fs).contains("norecovery"));
        }
        Ok(())
    }

    /// こわれを見つけた: errors=remount-ro なら、もう書かせない (Linux の ext4_handle_error)
    // [lockless]
    pub(super) fn on_error(&self) {
        if self.errors.load(Ordering::Relaxed) == ERRORS_RO && !self.ro && !self.halted.swap(true, Ordering::Relaxed) {
            println!("extfs: error: {} takes no more writes (errors=remount-ro)", self.name);
        }
    }
}

impl ExtInode {
    /// 使う人がいなくなった (Linux の ext4_put_super): みな書いて、きれいに止め、区画を放す
    pub(super) fn last_unmount(&self) {
        if self.fs.is_root() {
            return;
        }
        let root = self.at(ROOT_INO);
        // 眠って待てるものを先に
        if let Err(e) = crate::vfs::sync_one_wait(&root, None) {
            println!("extfs: error: {} blocks of {} were not written before the unmount ({})", self.fs.dirty_bytes().0 / self.fs.bsize as u64, self.fs.name, e);
        }
        // 名前とページの覚えは、ここの inode とページをつかんでいる
        crate::vfs::forget_fs(self.fs.fs);
        crate::vm::forget_fs(self.fs.fs);
        if let Err(e) = crate::proc::flush_sleepable(|| self.fs.settle(true)) {
            println!("extfs: cannot mark {} clean: error {}", self.fs.name, e);
        }
        self.fs.seal(true);
        self.fs.dead.store(true, Ordering::Relaxed);
        // 書き出しのスレッドが、根を放すまで (放した人が reap する)
        crate::vfs::wait_synced(self.fs.fs);
    }
}

impl Drop for ExtFs {
    fn drop(&mut self) {
        self.drop_cache();
        crate::vfs::fs_gone(self.fs);
    }
}
