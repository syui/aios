// FAT12 / FAT16 / FAT32 (vfat)。ESP やラズパイの boot の区画を /boot に入れて、aipkg で
// カーネル (/boot/Image) を入れかえられるようにする
//
// 長い名前 (LFN) を読み書きする。8.3 に収まる名前は短い名前だけにし、小文字は
// NT の小文字の印 (Linux の vfat や Windows と同じ) で表す。
// 持ち主やモードはないので、ディレクトリは 0755、ファイルは 0755 (実行もできるように) に見せる。
// FAT (クラスタの表) とディレクトリのセクタはメモリに持つ。書きかえたものは、名前を変える操作 (作る、消す、rename、
// 切りつめる) なら終わりに書き、write なら close か sync か、書いてから 5 秒 (AGE) の書き出しまで待つ。ファイルの中身も、
// 続けて書かれた分は TAIL_MAX までためて 1 度に書く。USB のメモリは、小さい書きこみが大きさによらず 1 回に 0.1 秒
// かかることがあり (write のたびに中身、FAT の写し、FSInfo、ディレクトリを書くと、20 MB に数分)、そのあいだ同じ
// ディスクの読みも待つ。順は、伸ばすときは 中身 → FAT → ディレクトリ、放すときはディレクトリ → FAT (途中で電源が
// 切れても、名前が空いたクラスタを指さないように)。
// FAT32 の FSInfo (空きの数と次の空き) も FAT を書くときに書きなおす。
//
// USB のディスクは読み書きを待つあいだ眠る (ほかの CPU が大きなロックをとる) ので、操作はファイルシステムごとの眠る
// ロック (lock) で 1 つずつにして、RefCell は読み書きをまたいで借りない。開いたファイルも借りたままにしない (sleeps)。
// meta は、開いたファイルを借りて呼ばれることがある (lseek の SEEK_END) ので、覚えていればロックも読み書きもしない。
use crate::block::{self, Part, SECTOR};
use crate::file::{FileOps, Kind};
use crate::memlayout::PGSIZE;
use crate::tmpfs::statfs_bytes;
use crate::vfs::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;
use crate::cell::RefCell;
use core::cell::Cell;

const ATTR_RO: u8 = 0x01;
const ATTR_VOLUME: u8 = 0x08;
const ATTR_DIR: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LFN: u8 = 0x0f;
const LOWER_BASE: u8 = 0x08;
const LOWER_EXT: u8 = 0x10;
const MSDOS_SUPER_MAGIC: u64 = 0x4d44;

/// もとの装置
enum Dev {
    /// 区画。マウントしているあいだディスクをつかむ (外した USB のディスクは、umount まで放さない)
    Part(Part, #[allow(dead_code)] block::DiskRef),
    /// ほかのブロック装置 (loop) を開いた口と、その番号
    Node(Rc<dyn FileOps>, (u32, u32)),
}

impl Dev {
    /// セクタの数
    fn len(&self) -> u64 {
        match self {
            Dev::Part(p, _) => p.len,
            Dev::Node(o, _) => o.size().unwrap_or(0).max(0) as u64 / SECTOR as u64,
        }
    }

    fn num(&self) -> (u32, u32) {
        match self {
            Dev::Part(p, _) => block::dev_of_part(p),
            Dev::Node(_, n) => *n,
        }
    }

    fn read(&self, s: u64, buf: &mut [u8]) -> Result<(), i64> {
        match self {
            Dev::Part(p, _) => block::read_part(p, s, buf),
            // 短いのは、装置の終わりをまたいだ
            Dev::Node(o, _) => o.read_at(s as usize * SECTOR, buf).and_then(|n| if n == buf.len() { Ok(()) } else { Err(-EIO) }),
        }
    }

    fn write(&self, s: u64, data: &[u8]) -> Result<(), i64> {
        match self {
            Dev::Part(p, _) => block::write_part(p, s, data),
            Dev::Node(o, _) => o.write_at(s as usize * SECTOR, data).and_then(|n| if n == data.len() { Ok(()) } else { Err(-EIO) }),
        }
    }

    /// 書きこみのキャッシュをディスクへ (loop なら、もとのファイルの fsync)
    fn flush(&self) -> Result<(), i64> {
        match self {
            Dev::Part(p, _) => block::flush(p, true),
            Dev::Node(o, _) => o.fsync(),
        }
    }
}

pub struct FatFs {
    id: usize,
    dev: Dev,
    /// ディスクに書いて、まだ書きこみのキャッシュを出していない (sync で出す)
    cached: Cell<bool>,
    /// FAT の 1 つの大きさ (12、16、32 ビット)
    bits: u8,
    /// クラスタの大きさ (バイト)
    csize: usize,
    /// セクタの番号 (区画の中)
    fat_start: u64,
    fat_sectors: u64,
    nfats: u64,
    /// FAT12 と FAT16 のルートディレクトリ (決まった場所) と、そのエントリ数
    root_start: u64,
    root_entries: usize,
    data_start: u64,
    clusters: u32,
    root_cluster: u32,
    fat: RefCell<Vec<u8>>,
    /// 次に空きを探し始めるクラスタ
    hint: RefCell<u32>,
    /// 書きかえて、まだディスクに書いていない FAT のセクタ
    dirty: RefCell<BTreeSet<u64>>,
    /// ディレクトリのセクタの覚え (区画の中のセクタ → 中身と、まだディスクに書いていないか)
    dirs: RefCell<BTreeMap<u64, ([u8; SECTOR], bool)>>,
    /// 続けて書かれた、まだディスクに書いていないファイルの中身 (はじめのセクタと中身)
    tail: RefCell<(u64, Vec<u8>)>,
    /// 書いていないものができた時刻 (ticks。0 はなし)
    since: Cell<u64>,
    /// 眠るロック: 持っているプロセスの pid と、重ねてとった数
    owner: Cell<u32>,
    depth: Cell<u32>,
    /// 鎖の覚え (最初のクラスタ → 鎖)。大きいファイルを何度もたどらないように
    chains: RefCell<BTreeMap<u32, Rc<Vec<u32>>>>,
    /// いま使っているファイル (だれかの FatNode がある Slot)。場所 → Slot。消したものはここにない
    slots: RefCell<BTreeMap<(u32, usize), alloc::rc::Weak<Slot>>>,
    /// 使っているファイルの番号 (Slot::ino)
    inos: RefCell<BTreeSet<u64>>,
    next_ino: Cell<u64>,
    /// 消したか名前を変えたファイルの、最後の口が閉じたもの: 次にロックを取ったときに (reap) 捨てる番号と、空ける鎖のはじめ
    /// (0 はなし)
    dead: RefCell<Vec<(u64, u32)>>,
    /// FAT32 の FSInfo のセクタ (0 はなし)
    info: u64,
}

/// FatFs::open が装置を読めなかった
const UNREADABLE: &str = "read error";
/// 1 回に読み書きする大きさの上限
const IO_MAX: usize = 64 * 1024;
/// 続けて書かれた中身をどこまでためるか
const TAIL_MAX: usize = 128 * 1024;
/// 書き出しのスレッドが書くまで待つ時間 (ticks。Linux の dirty_writeback_centisecs と同じ 5 秒)
const AGE: u64 = 5 * crate::timer::HZ;
/// ディレクトリのセクタをいくつまで覚えるか (書いていないものは数によらず持つ)
const DIRS_MAX: usize = 512;
/// 1 つのディレクトリのエントリの上限 (Linux の FAT_MAX_DIR_SIZE / 32)
const DIR_ENTRIES_MAX: usize = (2 << 20) / 32;

/// FatFs::lock の番
struct Held<'a>(&'a FatFs);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let n = self.0.depth.get() - 1;
        self.0.depth.set(n);
        if n == 0 {
            crate::proc::wakeup(self.0.chan());
        }
    }
}

impl Drop for FatFs {
    /// umount のあと: ふつうは close か sync で書けている (MAP_SHARED で書いてすぐの umount だけのこる)
    fn drop(&mut self) {
        if let Err(e) = self.commit() {
            crate::println!("vfat: error {}", e);
        }
        crate::vfs::fs_gone(self.id);
    }
}

/// ディレクトリの中のエントリの場所: (ディレクトリの最初のクラスタ (0 は FAT12 と FAT16 のルート), 何番目か)
#[derive(Clone, Copy, PartialEq)]
struct Loc {
    dir: u32,
    idx: usize,
}

/// 使っているファイル 1 つ (Linux のメモリの inode)。FAT の番号はエントリの場所なので、開いたまま消したり名前を変えたり
/// すると、同じ場所に来たほかのファイルとまざる: 場所はここに持って名前を変えたら移し、消したら中身のエントリを持つ
struct Slot {
    fs: Rc<FatFs>,
    /// None はルート
    loc: Cell<Option<Loc>>,
    /// 場所 loc のエントリの、いまの中身 (書くのは write_entry だけなので、いつも同じ)。meta は、これを見るだけで、眠らない:
    /// 開いたファイルを借りたまま聞くところがたくさんある (ディスクを読んで眠ると、そのあいだに close した人が panic させる)
    ent: Cell<[u8; 32]>,
    /// 消したファイルと、O_TMPFILE の、まだ名前のないファイルのエントリ (ディスクにはない)。鎖は、最後の口が閉じたら空ける
    /// (Linux の fat_evict_inode)
    gone: Cell<Option<[u8; 32]>>,
    /// link で名前をつけられる O_TMPFILE (Linux の I_LINKABLE)
    linkable: Cell<bool>,
    /// 番号: 場所で決まるもの (loc_ino)。それを使っているものがほかにあれば、ほかにない数
    ino: u64,
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(l) = self.loc.get()
            && self.gone.get().is_none()
        {
            self.fs.slots.borrow_mut().remove(&(l.dir, l.idx));
        }
        // 移ったか消したものの番号は、ほかのファイルのものになる: ページキャッシュを捨ててから (reap) 使いまわす
        let gone = self.gone.get();
        if gone.is_none() && self.loc.get().is_none_or(|l| loc_ino(l) == self.ino) {
            self.fs.inos.borrow_mut().remove(&self.ino);
            return;
        }
        self.fs.dead.borrow_mut().push((self.ino, gone.map_or(0, |e| cluster_of(&e))));
        self.fs.touched();
    }
}

/// 場所で決まる番号
fn loc_ino(l: Loc) -> u64 {
    ((l.dir as u64) << 20) | (l.idx as u64 + 2)
}

pub struct FatNode {
    fs: Rc<FatFs>,
    slot: Rc<Slot>,
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

/// マウントしているブロック装置の FAT (同じ装置は同じものを使う: Linux の get_tree_bdev の sget)
static MOUNTED: crate::cell::Bkl<Vec<((u32, u32), alloc::rc::Weak<FatFs>)>> = crate::cell::Bkl::new(Vec::new());

/// mount -t vfat DEV DIR (ブロック装置の FAT。Linux の vfat_fs_type の get_tree_bdev): 装置は lookup_bdev で、FAT で
/// なければ EINVAL、読めなければ (中身のない loop も) EIO、書けない装置を書けるようには EACCES、同じ装置を ro と rw のちがいでは EBUSY。印は Linux の既定
/// (fmask、dmask、codepage、iocharset、shortname、errors) を出す。data のオプションはまだ見ない
pub fn mount_dev(source: Option<&str>, _data: &str, ro: bool) -> Result<InodeRef, i64> {
    const EACCES: i64 = 13;
    const EBUSY: i64 = 16;
    let bd = crate::sysfile::lookup_bdev(source.ok_or_else(crate::why::inval)?)?;
    let find = || MOUNTED.get().iter().find(|(d, _)| *d == bd).and_then(|(_, w)| w.upgrade());
    if crate::vfs::still_mounted(&|| find().map(|fs| fs.id))? {
        let fs = find().ok_or(-EBUSY)?;
        return if crate::vfs::sb_ro(fs.id) != ro { Err(-EBUSY) } else { Ok(fs.root()) };
    }
    MOUNTED.get().retain(|(_, w)| w.strong_count() > 0);
    let (dev, dev_ro) = match block::part_of_dev(bd.0, bd.1) {
        Some(p) => {
            let ro = block::read_only(&p);
            (Dev::Part(p, block::DiskRef::new(&p, true)?), ro)
        }
        None => {
            let Kind::Ops(o) = crate::file::open_blkdev(bd.0, bd.1, crate::file::O_EXCL | if ro { crate::file::O_RDONLY } else { crate::file::O_RDWR })? else { return Err(-6) };
            let (dev_ro, lbs) = o.bdev().unwrap_or((false, SECTOR as u32));
            // 512 バイトずつ読み書きできないもの (Linux の「logical sector size too small for device」)
            if lbs as usize > SECTOR {
                return Err(-EIO);
            }
            (Dev::Node(o, bd), dev_ro)
        }
    };
    if !ro && dev_ro {
        return Err(-EACCES);
    }
    let fs = FatFs::open(dev).map_err(|e| if e == UNREADABLE { -EIO } else { crate::why::inval() })?;
    crate::vfs::set_sb_ro(fs.id, ro);
    crate::vfs::set_fs_opts(fs.id, String::from(",fmask=0022,dmask=0022,codepage=437,iocharset=iso8859-1,shortname=mixed,errors=remount-ro"));
    MOUNTED.get().push((bd, Rc::downgrade(&fs)));
    Ok(fs.root())
}

impl FatFs {
    /// 起動のときに、区画 p の FAT を開く (あとから同じ装置をマウントする人とは、同じものを使う)
    pub fn mount(p: Part) -> Result<Rc<FatFs>, &'static str> {
        let fs = Self::open(Dev::Part(p, block::DiskRef::new(&p, true).map_err(|_| "busy")?))?;
        MOUNTED.get().push((block::dev_of_part(&p), Rc::downgrade(&fs)));
        Ok(fs)
    }

    fn open(dev: Dev) -> Result<Rc<FatFs>, &'static str> {
        let mut bs = vec![0u8; SECTOR];
        dev.read(0, &mut bs).map_err(|_| UNREADABLE)?;
        if bs[510] != 0x55 || bs[511] != 0xaa || u16_at(&bs, 11) as usize != SECTOR {
            return Err("not FAT");
        }
        let spc = bs[13] as usize;
        let reserved = u16_at(&bs, 14) as u64;
        let nfats = bs[16] as u64;
        let root_entries = u16_at(&bs, 17) as usize;
        let total = match u16_at(&bs, 19) {
            0 => u32_at(&bs, 32) as u64,
            n => n as u64,
        };
        // FAT32 かは、クラスタの数でなく、FAT16 の大きさのところが 0 かで (Linux の fat_fill_super。小さな ESP の FAT32 もある)
        let fat32 = u16_at(&bs, 22) == 0;
        let fat_sectors = if fat32 { u32_at(&bs, 36) } else { u16_at(&bs, 22) as u32 } as u64;
        // Linux の fat_read_bpb と同じ見かた
        if !spc.is_power_of_two() || nfats == 0 || fat_sectors == 0 || reserved == 0 || root_entries % (SECTOR / 32) != 0 {
            return Err("not FAT");
        }
        let root_sectors = (root_entries * 32).div_ceil(SECTOR) as u64;
        let fat_start = reserved;
        let root_start = fat_start + nfats * fat_sectors;
        let data_start = root_start + root_sectors;
        if data_start >= total.min(dev.len()) {
            return Err("the FAT does not fit in the disk");
        }
        let clusters = (total - data_start) / spc as u64;
        let (bits, most) = match clusters {
            _ if fat32 => (32, 0x0fff_fff6),
            ..=0xff4 => (12, 0xff4),
            _ => (16, 0xfff4),
        };
        // FAT にのるだけ (Linux の fat_fill_super の fat_clusters)
        let clusters = clusters.min((fat_sectors * SECTOR as u64 * 8 / bits).saturating_sub(2));
        if clusters == 0 || clusters > most {
            return Err("too many clusters");
        }
        let clusters = clusters as u32;
        let root_cluster = if fat32 { u32_at(&bs, 44) } else { 0 };
        if fat32 && !(2..clusters as u64 + 2).contains(&(root_cluster as u64)) {
            return Err("bad root cluster");
        }
        // 覚えるのは、クラスタのある分だけ (大きさは FAT の言うままなので、とれなければマウントをことわる)
        let mut fat = crate::heap::try_vec(((clusters as usize + 2) * bits as usize).div_ceil(8).next_multiple_of(SECTOR), true).map_err(|_| "out of memory")?;
        for (i, chunk) in fat.chunks_mut(IO_MAX).enumerate() {
            dev.read(fat_start + (i * IO_MAX / SECTOR) as u64, chunk).map_err(|_| UNREADABLE)?;
        }
        let mut info = if fat32 { u16_at(&bs, 48) as u64 } else { 0 };
        if info != 0 {
            let mut sec = vec![0u8; SECTOR];
            if dev.read(info, &mut sec).is_err() || u32_at(&sec, 0) != 0x4161_5252 || u32_at(&sec, 484) != 0x6141_7272 {
                info = 0;
            }
        }
        let id = new_fs_id();
        let (ma, mi) = dev.num();
        crate::vfs::set_fs_dev(id, ma, mi);
        Ok(Rc::new(FatFs {
            id,
            dev,
            cached: Cell::new(false),
            bits: bits as u8,
            csize: spc * SECTOR,
            fat_start,
            fat_sectors,
            nfats,
            root_start,
            root_entries,
            data_start,
            clusters,
            root_cluster,
            fat: RefCell::new(fat),
            hint: RefCell::new(2),
            dirty: RefCell::new(BTreeSet::new()),
            dirs: RefCell::new(BTreeMap::new()),
            tail: RefCell::new((0, Vec::new())),
            since: Cell::new(0),
            owner: Cell::new(0),
            depth: Cell::new(0),
            chains: RefCell::new(BTreeMap::new()),
            slots: RefCell::new(BTreeMap::new()),
            inos: RefCell::new(BTreeSet::new()),
            next_ino: Cell::new(1 << 60),
            dead: RefCell::new(Vec::new()),
            info,
        }))
    }

    pub fn kind(&self) -> &'static str {
        match self.bits {
            12 => "FAT12",
            16 => "FAT16",
            _ => "FAT32",
        }
    }

    pub fn root(self: &Rc<Self>) -> InodeRef {
        self.node(None, [0; 32])
    }

    /// 場所 loc (いまの中身は e) のファイル。もう使っているものなら、その Slot を
    fn node(self: &Rc<Self>, loc: Option<Loc>, e: [u8; 32]) -> InodeRef {
        let old = loc.and_then(|l| self.slots.borrow().get(&(l.dir, l.idx)).and_then(|w| w.upgrade()));
        let slot = old.unwrap_or_else(|| {
            let mut ino = loc.map_or(1, loc_ino);
            if let Some(l) = loc {
                if !self.inos.borrow_mut().insert(ino) {
                    // そこから移ったファイルか、消したファイルがまだ使っている
                    ino = self.free_ino();
                }
                let s = Rc::new(Slot { fs: self.clone(), loc: Cell::new(loc), ent: Cell::new(e), gone: Cell::new(None), linkable: Cell::new(false), ino });
                self.slots.borrow_mut().insert((l.dir, l.idx), Rc::downgrade(&s));
                return s;
            }
            Rc::new(Slot { fs: self.clone(), loc: Cell::new(None), ent: Cell::new(e), gone: Cell::new(None), linkable: Cell::new(false), ino })
        });
        Rc::new(FatNode { fs: self.clone(), slot })
    }

    /// 場所で決まる番号のどれともちがう番号
    fn free_ino(&self) -> u64 {
        let ino = self.next_ino.get();
        self.next_ino.set(ino + 1);
        self.inos.borrow_mut().insert(ino);
        ino
    }

    /// (dir, idx) のエントリ e がなくなる: 使っているものがあれば、鎖ごとあずけて true。なければ、鎖は呼ぶ側が空ける
    fn slot_gone(&self, dir: u32, idx: usize, e: &[u8; 32]) -> bool {
        let Some(s) = self.slots.borrow_mut().remove(&(dir, idx)).and_then(|w| w.upgrade()) else {
            self.slot_changed(dir, idx);
            return false;
        };
        s.gone.set(Some(*e));
        true
    }

    /// (dir, idx) のエントリが (ndir, nidx) に移って、e になった
    fn slot_moved(&self, dir: u32, idx: usize, ndir: u32, nidx: usize, e: &[u8; 32]) {
        let w = self.slots.borrow_mut().remove(&(dir, idx));
        match w.and_then(|w| w.upgrade()) {
            Some(s) => {
                s.loc.set(Some(Loc { dir: ndir, idx: nidx }));
                s.ent.set(*e);
                self.slots.borrow_mut().insert((ndir, nidx), Rc::downgrade(&s));
            }
            None => self.slot_changed(dir, idx),
        }
    }

    /// 2 つの場所のエントリが入れかわって、a は ea に、b は eb になった (RENAME_EXCHANGE)
    fn slots_swapped(&self, a: Loc, b: Loc, ea: &[u8; 32], eb: &[u8; 32]) {
        let take = |l: Loc| self.slots.borrow_mut().remove(&(l.dir, l.idx)).and_then(|w| w.upgrade());
        let (at_a, at_b) = (take(a), take(b));
        for (s, from, to, e) in [(at_a, a, b, eb), (at_b, b, a, ea)] {
            match s {
                Some(s) => {
                    s.loc.set(Some(to));
                    s.ent.set(*e);
                    self.slots.borrow_mut().insert((to.dir, to.idx), Rc::downgrade(&s));
                }
                None => self.slot_changed(from.dir, from.idx),
            }
        }
    }

    // ---- FAT (クラスタの鎖) ----

    fn chan(&self) -> usize {
        &self.owner as *const _ as usize
    }

    /// ファイルシステムの操作を 1 つずつに (読み書きを待って眠るあいだも)。同じプロセスは重ねてとれる
    fn lock(&self) -> Held<'_> {
        crate::cell::may_sleep("may wait for a FAT disk");
        let me = crate::proc::try_current().map_or(0, |p| p.pid);
        while self.depth.get() != 0 && self.owner.get() != me {
            crate::proc::sleep_io(self.chan());
        }
        self.owner.set(me);
        self.depth.set(self.depth.get() + 1);
        self.reap();
        Held(self)
    }

    /// 閉じた、消したファイルの鎖を空ける (FAT の写しを書きかえるだけ)
    fn reap(&self) {
        while let Some((ino, c)) = {
            let x = self.dead.borrow_mut().pop();
            x
        } {
            crate::vm::file_changed((self.id, ino));
            self.inos.borrow_mut().remove(&ino);
            let _ = self.free_chain(c);
        }
    }

    fn eoc(&self) -> u32 {
        match self.bits {
            12 => 0xfff,
            16 => 0xffff,
            _ => 0x0fff_ffff,
        }
    }

    /// 鎖の終わりか。このディスクにないクラスタ (こわれた FAT) も、そこで切れているとする
    fn is_end(&self, c: u32) -> bool {
        c < 2 || c - 2 >= self.clusters
    }

    fn next(&self, c: u32) -> u32 {
        let f = self.fat.borrow();
        let c = c as usize;
        match self.bits {
            // 3 バイトに 2 つ
            12 => (u16_at(&f, c * 3 / 2) as u32 >> (c % 2 * 4)) & 0xfff,
            16 => u16_at(&f, c * 2) as u32,
            _ => u32_at(&f, c * 4) & 0x0fff_ffff,
        }
    }

    fn set_next(&self, c: u32, v: u32) -> Result<(), i64> {
        // 鎖の覚えを直す: 終わりに足すならその鎖に足し、空きをとるだけならそのまま、ほかは忘れる
        let old = self.next(c);
        {
            let mut ch = self.chains.borrow_mut();
            if old == 0 {
            } else if self.is_end(old) && !self.is_end(v) {
                if let Some(chain) = ch.values_mut().find(|k| k.last() == Some(&c)) {
                    Rc::make_mut(chain).push(v);
                }
            } else {
                ch.clear();
            }
        }
        let (off, n) = {
            let mut f = self.fat.borrow_mut();
            let c = c as usize;
            match self.bits {
                12 => {
                    // となりの 4 ビットはそのまま。セクタをまたぐことがある
                    let (o, sh) = (c * 3 / 2, c % 2 * 4);
                    let new = u16_at(&f, o) & !(0xfff << sh) | (v as u16 & 0xfff) << sh;
                    f[o..o + 2].copy_from_slice(&new.to_le_bytes());
                    (o, 2)
                }
                16 => {
                    f[c * 2..c * 2 + 2].copy_from_slice(&(v as u16).to_le_bytes());
                    (c * 2, 2)
                }
                _ => {
                    let old = u32_at(&f, c * 4) & 0xf000_0000;
                    f[c * 4..c * 4 + 4].copy_from_slice(&(old | (v & 0x0fff_ffff)).to_le_bytes());
                    (c * 4, 4)
                }
            }
        };
        self.dirty.borrow_mut().extend([(off / SECTOR) as u64, ((off + n - 1) / SECTOR) as u64]);
        self.touched();
        Ok(())
    }

    /// 書いていないものができた
    fn touched(&self) {
        if self.since.get() == 0 {
            self.since.set(crate::timer::ticks().max(1));
        }
    }

    fn write(&self, s: u64, data: &[u8]) -> Result<(), i64> {
        self.cached.set(true);
        self.dev.write(s, data)
    }

    /// ためた中身を書く。しくじったら戻す (ロックを持っているので、そのあいだにほかのものは足されない)
    fn put_tail(&self) -> Result<(), i64> {
        let (s, v) = core::mem::take(&mut *self.tail.borrow_mut());
        if v.is_empty() {
            return Ok(());
        }
        let r = self.write(s, &v);
        if r.is_err() {
            *self.tail.borrow_mut() = (s, v);
        }
        r
    }

    /// ファイルの中身のセクタを読む (ためた分にかかるなら、書いてから)
    fn read_data(&self, s: u64, buf: &mut [u8]) -> Result<(), i64> {
        let hit = {
            let t = self.tail.borrow();
            s < t.0 + (t.1.len() / SECTOR) as u64 && t.0 < s + (buf.len() / SECTOR) as u64
        };
        if hit {
            self.put_tail()?;
        }
        self.dev.read(s, buf)
    }

    /// ファイルの中身のセクタを書く: ためた分に続くなら足し、続かなければ、ためた分を書いてからためる
    fn write_data(&self, s: u64, data: Vec<u8>) -> Result<(), i64> {
        let next = {
            let t = self.tail.borrow();
            !t.1.is_empty() && t.0 + (t.1.len() / SECTOR) as u64 == s && t.1.len() + data.len() <= TAIL_MAX
        };
        if next {
            self.tail.borrow_mut().1.extend_from_slice(&data);
        } else {
            self.put_tail()?;
            *self.tail.borrow_mut() = (s, data);
        }
        self.touched();
        if self.tail.borrow().1.len() >= TAIL_MAX { self.put_tail() } else { Ok(()) }
    }

    /// 書きかえた FAT のセクタを、すべての写しに書く。しくじったら、書いていない印を戻す (次の書き出しでまた書く)
    fn put_fat(&self) -> Result<(), i64> {
        let dirty = core::mem::take(&mut *self.dirty.borrow_mut());
        if dirty.is_empty() {
            return Ok(());
        }
        let r = (|| {
            if self.info != 0 {
                let mut sec = [0u8; SECTOR];
                self.dev.read(self.info, &mut sec)?;
                sec[488..492].copy_from_slice(&(self.free_count() as u32).to_le_bytes());
                sec[492..496].copy_from_slice(&self.hint.borrow().to_le_bytes());
                self.write(self.info, &sec)?;
            }
            // 続いたセクタはまとめて
            let v: Vec<u64> = dirty.iter().copied().collect();
            for run in v.chunk_by(|a, b| a + 1 == *b).flat_map(|r| r.chunks(IO_MAX / SECTOR)) {
                let at = run[0] as usize * SECTOR;
                let data = self.fat.borrow()[at..at + run.len() * SECTOR].to_vec();
                for i in 0..self.nfats {
                    self.write(self.fat_start + i * self.fat_sectors + run[0], &data)?;
                }
            }
            Ok(())
        })();
        if r.is_err() {
            self.dirty.borrow_mut().extend(dirty);
        }
        r
    }

    /// 書きかえたディレクトリのセクタを書く
    fn put_dirs(&self) -> Result<(), i64> {
        // ディレクトリに足したクラスタの 0 が、ためた分にあるかもしれない
        self.put_tail()?;
        let dirty: Vec<u64> = self.dirs.borrow().iter().filter(|(_, d)| d.1).map(|(s, _)| *s).collect();
        for s in dirty {
            let Some(sec) = self.dirs.borrow().get(&s).map(|d| d.0) else { continue };
            self.write(s, &sec)?;
            if let Some(d) = self.dirs.borrow_mut().get_mut(&s) {
                d.1 = d.0 != sec;
            }
        }
        Ok(())
    }

    /// 開いているものがあるまま、読むだけにした (Inode::seal) あとの書き
    fn check_rw(&self) -> Result<(), i64> {
        if crate::vfs::sb_ro(self.id) { Err(-30) } else { Ok(()) }
    }

    /// 書いていないものをみな書く (中身、FAT、ディレクトリの順に)
    fn commit(&self) -> Result<(), i64> {
        self.reap();
        self.put_tail()?;
        self.put_fat()?;
        self.put_dirs()?;
        self.since.set(0);
        Ok(())
    }

    /// ディレクトリのセクタ s の中身に f を (覚えていなければ読む)。f が真を返せば、書いていない印をつける
    fn dir_sector<R>(&self, s: u64, f: impl FnOnce(&mut [u8; SECTOR]) -> (R, bool)) -> Result<R, i64> {
        crate::cell::may_sleep("may read a FAT directory");
        let known = self.dirs.borrow().contains_key(&s);
        let _l = if known { None } else { Some(self.lock()) };
        if !self.dirs.borrow().contains_key(&s) {
            let mut sec = [0u8; SECTOR];
            self.read_data(s, &mut sec)?;
            let mut m = self.dirs.borrow_mut();
            if m.len() >= DIRS_MAX {
                m.retain(|_, d| d.1);
            }
            m.insert(s, (sec, false));
        }
        let mut m = self.dirs.borrow_mut();
        let d = m.get_mut(&s).ok_or(-EIO)?;
        let (r, wrote) = f(&mut d.0);
        d.1 |= wrote;
        if wrote {
            self.touched();
        }
        Ok(r)
    }

    /// クラスタ c が空くか、新しく使われる: ディレクトリだったときの覚えを捨てる
    fn forget_dir(&self, c: u32) {
        let s = self.cluster_sector(c);
        let mut m = self.dirs.borrow_mut();
        for k in s..s + (self.csize / SECTOR) as u64 {
            m.remove(&k);
        }
    }

    /// 空いたクラスタを 1 つとって鎖の終わりにする (zero なら中身を 0 に)
    fn alloc(&self, zero: bool) -> Result<u32, i64> {
        let start = *self.hint.borrow();
        for k in 0..self.clusters {
            let c = 2 + (start - 2 + k) % self.clusters;
            if self.next(c) == 0 {
                self.set_next(c, self.eoc())?;
                *self.hint.borrow_mut() = c + 1;
                self.forget_dir(c);
                if zero {
                    self.write_cluster(c, 0, &vec![0u8; self.csize])?;
                }
                return Ok(c);
            }
        }
        Err(-ENOSPC)
    }

    /// c から始まる鎖をすべて空きに
    fn free_chain(&self, mut c: u32) -> Result<(), i64> {
        while !self.is_end(c) {
            let n = self.next(c);
            self.forget_dir(c);
            self.set_next(c, 0)?;
            c = n;
        }
        Ok(())
    }

    fn chain(&self, first: u32) -> Rc<Vec<u32>> {
        if let Some(v) = self.chains.borrow().get(&first) {
            return v.clone();
        }
        let mut v = Vec::new();
        let mut c = first;
        while !self.is_end(c) && v.len() <= self.clusters as usize {
            v.push(c);
            c = self.next(c);
        }
        let v = Rc::new(v);
        if !v.is_empty() {
            let mut ch = self.chains.borrow_mut();
            if ch.len() >= 64 {
                ch.clear();
            }
            ch.insert(first, v.clone());
        }
        v
    }

    fn cluster_sector(&self, c: u32) -> u64 {
        self.data_start + (c as u64 - 2) * (self.csize / SECTOR) as u64
    }

    /// 鎖 chain の中の off バイト目から len バイトを、つながったクラスタはまとめて読み書きする。鎖が足りなければ (こわれた
    /// FAT) EIO
    fn file_io(&self, chain: &[u32], off: usize, len: usize, mut f: impl FnMut(u64, usize, usize, usize) -> Result<(), i64>) -> Result<(), i64> {
        let cs = self.csize;
        let mut done = 0;
        while done < len {
            let pos = off + done;
            let k = pos / cs;
            if k >= chain.len() {
                return Err(-EIO);
            }
            // k から続いているクラスタの数
            let mut run = 1;
            while k + run < chain.len() && chain[k + run] == chain[k] + run as u32 && run * cs < IO_MAX {
                run += 1;
            }
            let n = ((k + run) * cs - pos).min(len - done).min(IO_MAX);
            f(self.cluster_sector(chain[k]), pos - k * cs, done, n)?;
            done += n;
        }
        Ok(())
    }

    fn write_cluster(&self, c: u32, off: usize, buf: &[u8]) -> Result<(), i64> {
        self.io(self.cluster_sector(c), off, buf.len(), |d, r| d[r].copy_from_slice(buf), true)
    }

    /// base セクタから off バイト目の len バイトを読み (書き) する。セクタの途中なら読んでから
    fn io(&self, base: u64, off: usize, len: usize, f: impl FnOnce(&mut [u8], core::ops::Range<usize>), write: bool) -> Result<(), i64> {
        let first = off / SECTOR;
        let last = (off + len).div_ceil(SECTOR);
        let mut tmp = vec![0u8; (last - first) * SECTOR];
        let skip = off - first * SECTOR;
        let whole = write && skip == 0 && len == tmp.len();
        if !whole {
            self.read_data(base + first as u64, &mut tmp)?;
        }
        f(&mut tmp, skip..skip + len);
        if write { self.write_data(base + first as u64, tmp) } else { Ok(()) }
    }

    // ---- ディレクトリのエントリ ----

    /// ディレクトリ (dir は最初のクラスタ、0 は FAT12 と FAT16 のルート) の idx 番目のエントリの (セクタ, その中の位置)。
    /// 足りなければ extend のときクラスタを足す
    fn entry_pos(&self, dir: u32, idx: usize, extend: bool) -> Result<Option<(u64, usize)>, i64> {
        let byte = idx * 32;
        if dir == 0 && self.bits != 32 {
            if idx >= self.root_entries {
                return if extend { Err(-ENOSPC) } else { Ok(None) };
            }
            return Ok(Some((self.root_start + (byte / SECTOR) as u64, byte % SECTOR)));
        }
        // ディレクトリの大きさの上限 (Linux の FAT_MAX_DIR_SIZE: 2 MiB)。こわれた FAT の輪になった鎖も、ここで終わる
        if idx >= DIR_ENTRIES_MAX {
            return if extend { Err(-ENOSPC) } else { Ok(None) };
        }
        let dir = if dir == 0 { self.root_cluster } else { dir };
        let k = byte / self.csize;
        let mut chain = (*self.chain(dir)).clone();
        while chain.len() <= k {
            if !extend {
                return Ok(None);
            }
            let last = *chain.last().ok_or(-EIO)?;
            let c = self.alloc(true)?;
            self.set_next(last, c)?;
            chain.push(c);
        }
        let within = byte % self.csize;
        Ok(Some((self.cluster_sector(chain[k]) + (within / SECTOR) as u64, within % SECTOR)))
    }

    fn read_entry(&self, dir: u32, idx: usize) -> Result<Option<[u8; 32]>, i64> {
        let Some((s, o)) = self.entry_pos(dir, idx, false)? else { return Ok(None) };
        self.dir_sector(s, |sec| (Some(sec[o..o + 32].try_into().unwrap()), false))
    }

    fn write_entry(&self, dir: u32, idx: usize, e: &[u8; 32]) -> Result<(), i64> {
        let (s, o) = self.entry_pos(dir, idx, true)?.ok_or(-EIO)?;
        self.dir_sector(s, |sec| {
            sec[o..o + 32].copy_from_slice(e);
            ((), true)
        })?;
        let slot = self.slots.borrow().get(&(dir, idx)).and_then(|w| w.upgrade());
        if let Some(s) = slot {
            s.ent.set(*e);
        }
        Ok(())
    }

    /// ディレクトリの中身: (名前, 短い名前のエントリの位置, その 32 バイト, LFN を含めた最初の位置)
    fn list(&self, dir: u32) -> Result<Vec<(String, usize, [u8; 32], usize)>, i64> {
        let mut out = Vec::new();
        let mut lfn: Vec<(u8, [u16; 13])> = Vec::new();
        let mut lfn_start = 0;
        let mut idx = 0;
        while let Some(e) = self.read_entry(dir, idx)? {
            match e[0] {
                0x00 => break,
                0xe5 => lfn.clear(),
                _ if e[11] == ATTR_LFN => {
                    if e[0] & 0x40 != 0 {
                        lfn.clear();
                        lfn_start = idx;
                    }
                    let mut part = [0u16; 13];
                    for (k, o) in [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30].iter().enumerate() {
                        part[k] = u16_at(&e, *o);
                    }
                    lfn.push((e[13], part));
                }
                _ => {
                    if e[11] & ATTR_VOLUME == 0 {
                        let short = short_name(&e);
                        let sum = checksum(&e[..11]);
                        let name = if !lfn.is_empty() && lfn.iter().all(|(c, _)| *c == sum) {
                            // LFN は後ろの部分から並んでいる
                            let mut units: Vec<u16> = Vec::new();
                            for (_, p) in lfn.iter().rev() {
                                units.extend(p.iter().copied().take_while(|&u| u != 0 && u != 0xffff));
                            }
                            String::from_utf16_lossy(&units)
                        } else {
                            short
                        };
                        let first = if lfn.is_empty() { idx } else { lfn_start };
                        if name != "." && name != ".." {
                            out.push((name, idx, e, first));
                        }
                    }
                    lfn.clear();
                }
            }
            idx += 1;
        }
        Ok(out)
    }

    /// e がディレクトリで、ディレクトリ d がそれか、その下か (パスでは、大文字小文字のちがう名前がわからない)
    fn holds(&self, e: &[u8; 32], mut d: u32) -> Result<bool, i64> {
        if e[11] & ATTR_DIR != 0 {
            for _ in 0..self.clusters {
                if d == 0 {
                    break;
                }
                if d == cluster_of(e) {
                    return Ok(true);
                }
                d = self.read_entry(d, 1)?.map_or(0, |e| cluster_of(&e));
            }
        }
        Ok(false)
    }

    /// e がディレクトリなら、その .. を parent に
    fn set_dotdot(&self, e: &[u8; 32], parent: u32) -> Result<(), i64> {
        if e[11] & ATTR_DIR != 0
            && let Some(mut dd) = self.read_entry(cluster_of(e), 1)?
        {
            set_cluster(&mut dd, parent);
            self.write_entry(cluster_of(e), 1, &dd)?;
        }
        Ok(())
    }

    fn find(&self, dir: u32, name: &str) -> Result<(usize, [u8; 32], usize), i64> {
        self.list(dir)?
            .into_iter()
            .find(|(n, ..)| n.eq_ignore_ascii_case(name))
            .map(|(_, i, e, f)| (i, e, f))
            .ok_or(-ENOENT)
    }

    /// n 個続けて空いているエントリの先頭 (なければ終わりに足す)
    fn free_run(&self, dir: u32, n: usize) -> Result<usize, i64> {
        let mut idx = 0;
        let mut run = 0;
        loop {
            match self.read_entry(dir, idx)? {
                Some(e) if e[0] == 0x00 || e[0] == 0xe5 => {
                    run += 1;
                    if run == n {
                        return Ok(idx + 1 - n);
                    }
                }
                Some(_) => run = 0,
                // 終わり: ここから先に足していく
                None => return Ok(idx - run),
            }
            idx += 1;
        }
    }

    /// dir の idx のエントリ (ファイルの番号: FatNode::id) が、なくなるか別のファイルになる: ページキャッシュ (vm.rs) に
    /// 残っている、前のファイルのページを捨てる (同じ場所に作ったファイルが、前の中身を見ないように)
    fn slot_changed(&self, dir: u32, idx: usize) {
        crate::vm::file_changed((self.id, ((dir as u64) << 20) | (idx as u64 + 2)));
    }

    /// dir に name のエントリ (LFN + 短い名前) を作る。短い名前のエントリの位置を返す
    /// skip は、このあと消すエントリ (名前を変えるとき): 短い名前がそれと同じになってもよい
    fn add_entry(&self, dir: u32, name: &str, attr: u8, cluster: u32, size: u32, skip: Option<usize>) -> Result<usize, i64> {
        if name.is_empty() || name.len() > 255 || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) {
            return Err(crate::why::inval());
        }
        let existing: Vec<[u8; 11]> = self.list(dir)?.iter().filter(|x| Some(x.1) != skip).map(|(_, _, e, _)| e[..11].try_into().unwrap()).collect();
        let (short, case, need_lfn) = make_short(name, &existing);
        let units: Vec<u16> = name.encode_utf16().collect();
        let nlfn = if need_lfn { units.len().div_ceil(13) } else { 0 };
        let start = self.free_run(dir, nlfn + 1)?;
        let sum = checksum(&short);
        for k in 0..nlfn {
            // 名前の後ろの部分から先に並べる
            let seq = nlfn - k;
            let mut e = [0u8; 32];
            e[0] = seq as u8 | if k == 0 { 0x40 } else { 0 };
            e[11] = ATTR_LFN;
            e[13] = sum;
            for (j, o) in [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30].iter().enumerate() {
                let i = (seq - 1) * 13 + j;
                let u = match i.cmp(&units.len()) {
                    core::cmp::Ordering::Less => units[i],
                    core::cmp::Ordering::Equal => 0,
                    core::cmp::Ordering::Greater => 0xffff,
                };
                e[*o..*o + 2].copy_from_slice(&u.to_le_bytes());
            }
            self.write_entry(dir, start + k, &e)?;
        }
        let mut e = [0u8; 32];
        e[..11].copy_from_slice(&short);
        e[11] = attr;
        e[12] = case;
        set_cluster(&mut e, cluster);
        e[28..32].copy_from_slice(&size.to_le_bytes());
        stamp(&mut e, crate::timer::epoch_ns() / 1_000_000_000);
        let idx = start + nlfn;
        self.write_entry(dir, idx, &e)?;
        Ok(idx)
    }

    /// first から idx までのエントリ (LFN と短い名前) を消す
    fn remove_entries(&self, dir: u32, first: usize, idx: usize) -> Result<(), i64> {
        for i in first..=idx {
            if let Some(mut e) = self.read_entry(dir, i)? {
                e[0] = 0xe5;
                self.write_entry(dir, i, &e)?;
            }
        }
        Ok(())
    }

    fn free_count(&self) -> u64 {
        (2..self.clusters + 2).filter(|&c| self.next(c) == 0).count() as u64
    }
}

fn checksum(n: &[u8]) -> u8 {
    n.iter().fold(0u8, |s, &c| (s >> 1 | (s & 1) << 7).wrapping_add(c))
}

fn cluster_of(e: &[u8; 32]) -> u32 {
    (u16_at(e, 20) as u32) << 16 | u16_at(e, 26) as u32
}

fn set_cluster(e: &mut [u8; 32], c: u32) {
    e[20..22].copy_from_slice(&((c >> 16) as u16).to_le_bytes());
    e[26..28].copy_from_slice(&(c as u16).to_le_bytes());
}

/// 短い名前 (NT の小文字の印も見る)
fn short_name(e: &[u8; 32]) -> String {
    let base: String = e[0..8].iter().map(|&c| c as char).collect::<String>().trim_end().into();
    let ext: String = e[8..11].iter().map(|&c| c as char).collect::<String>().trim_end().into();
    let base = if e[12] & LOWER_BASE != 0 { base.to_ascii_lowercase() } else { base };
    let ext = if e[12] & LOWER_EXT != 0 { ext.to_ascii_lowercase() } else { ext };
    if ext.is_empty() { base } else { alloc::format!("{}.{}", base, ext) }
}

fn short_ok(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"!#$%&'()-@^_`{}~".contains(&c)
}

/// name の短い名前 (11 バイト)、NT の小文字の印、LFN が要るか
fn make_short(name: &str, existing: &[[u8; 11]]) -> ([u8; 11], u8, bool) {
    let (base, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    };
    let same_case = |s: &str| s.bytes().all(|c| !c.is_ascii_lowercase()) || s.bytes().all(|c| !c.is_ascii_uppercase());
    let fits = !base.is_empty() && base.len() <= 8 && ext.len() <= 3 && base.bytes().chain(ext.bytes()).all(short_ok) && same_case(base) && same_case(ext);
    let mut s = [b' '; 11];
    if fits {
        for (i, c) in base.bytes().enumerate() {
            s[i] = c.to_ascii_uppercase();
        }
        for (i, c) in ext.bytes().enumerate() {
            s[8 + i] = c.to_ascii_uppercase();
        }
        let mut case = 0;
        if base.bytes().any(|c| c.is_ascii_lowercase()) {
            case |= LOWER_BASE;
        }
        if ext.bytes().any(|c| c.is_ascii_lowercase()) {
            case |= LOWER_EXT;
        }
        if !existing.contains(&s) {
            return (s, case, false);
        }
    }
    // 長い名前: BASE~N.EXT の別名を作る
    let clean = |x: &str, n: usize| -> Vec<u8> { x.bytes().map(|c| c.to_ascii_uppercase()).filter(|&c| short_ok(c)).take(n).collect() };
    let b = clean(base, 6);
    let e = clean(ext, 3);
    for n in 1..1000 {
        let tail = alloc::format!("~{}", n);
        let mut s = [b' '; 11];
        let keep = b.len().min(8 - tail.len());
        s[..keep].copy_from_slice(&b[..keep]);
        s[keep..keep + tail.len()].copy_from_slice(tail.as_bytes());
        s[8..8 + e.len()].copy_from_slice(&e);
        if !existing.contains(&s) {
            return (s, 0, true);
        }
    }
    (s, 0, true)
}

/// FAT の日時 (UTC) を書く (作った時と書いた時)
fn stamp(e: &mut [u8; 32], secs: u64) {
    let (date, time) = fat_datetime(secs);
    e[14..16].copy_from_slice(&time.to_le_bytes());
    e[16..18].copy_from_slice(&date.to_le_bytes());
    e[18..20].copy_from_slice(&date.to_le_bytes());
    e[22..24].copy_from_slice(&time.to_le_bytes());
    e[24..26].copy_from_slice(&date.to_le_bytes());
}

fn fat_datetime(secs: u64) -> (u16, u16) {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // 1970-01-01 からの日数を年月日に (Howard Hinnant の方法)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    let y = (y - 1980).clamp(0, 127) as u16;
    let date = y << 9 | (m as u16) << 5 | d as u16;
    let time = ((rem / 3600) as u16) << 11 | (((rem / 60) % 60) as u16) << 5 | ((rem % 60) / 2) as u16;
    (date, time)
}

fn fat_to_epoch(date: u16, time: u16) -> u64 {
    let (y, m, d) = (1980 + (date >> 9) as i64, ((date >> 5) & 15) as i64, (date & 31) as i64);
    if m == 0 || d == 0 {
        return 0;
    }
    let (y2, m2) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days.max(0) as u64 * 86400 + (time >> 11) as u64 * 3600 + ((time >> 5) & 63) as u64 * 60 + (time & 31) as u64 * 2
}

impl FatNode {
    /// 自分のエントリ (ルートは None)。眠らない
    fn entry(&self) -> Option<[u8; 32]> {
        self.slot.gone.get().or_else(|| self.slot.loc.get().map(|_| self.slot.ent.get()))
    }

    fn save(&self, e: &[u8; 32]) -> Result<(), i64> {
        if self.slot.gone.get().is_some() {
            self.slot.gone.set(Some(*e));
            return Ok(());
        }
        let l = self.slot.loc.get().ok_or(-EPERM)?;
        self.fs.write_entry(l.dir, l.idx, e)
    }

    /// ディレクトリとしての番号 (子のエントリの dir に入る): 最初のクラスタ、ルートは 0
    fn dir_id(&self) -> Result<u32, i64> {
        match self.entry() {
            None => Ok(0),
            Some(e) if e[11] & ATTR_DIR != 0 => Ok(cluster_of(&e)),
            Some(_) => Err(-ENOTDIR),
        }
    }

    fn check_dir(&self) -> Result<u32, i64> {
        self.dir_id()
    }
}

impl Inode for FatNode {
    fn holds_data(&self) -> bool {
        true
    }
    fn id(&self) -> (usize, u64) {
        (self.fs.id, self.slot.ino)
    }

    fn meta(&self) -> Meta {
        let e = self.entry();
        let (dir, size, mtime) = match &e {
            None => (true, 0, 0),
            Some(e) => (e[11] & ATTR_DIR != 0, u32_at(e, 28) as u64, fat_to_epoch(u16_at(e, 24), u16_at(e, 22)) * 1_000_000_000),
        };
        let ro = e.as_ref().is_some_and(|e| e[11] & ATTR_RO != 0);
        let mode = if dir { S_IFDIR | 0o755 } else { S_IFREG | if ro { 0o555 } else { 0o755 } };
        Meta {
            ino: self.id().1,
            mode,
            nlink: if self.slot.gone.get().is_some() { 0 } else if dir { 2 } else { 1 },
            uid: 0,
            gid: 0,
            size,
            rdev: 0,
            // クラスタごとに数える (Linux の fat_fill_inode の i_blocks)
            blocks: size.next_multiple_of(self.fs.csize as u64) / 512,
            mtime,
            ctime: mtime,
            atime: mtime,
            // 作った日時と、その 10 ミリ秒の数 (Linux の vfat_getattr と fat_time_fat2unix)。根は 0
            btime: Some(e.as_ref().map_or(0, |e| fat_to_epoch(u16_at(e, 16), u16_at(e, 14)) * 1_000_000_000 + e[13] as u64 * 10_000_000)),
        }
    }

    /// クラスタの大きさ (Linux の fat_getattr)
    fn blksize(&self) -> u32 {
        self.fs.csize as u32
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    /// USB のディスクは、読み書きを待つあいだ眠る
    fn sleeps(&self) -> bool {
        true
    }

    /// close: write がのこした FAT とディレクトリを書く
    fn flush(&self) -> Result<(), i64> {
        let _l = self.fs.lock();
        self.fs.commit()
    }

    fn seal(&self, on: bool) -> bool {
        if on {
            // 先に止めてから: 書き出しは眠る
            let _l = self.fs.lock();
            crate::vfs::set_sb_ro(self.fs.id, true);
            if let Err(e) = self.fs.commit().and_then(|_| self.fs.dev.flush()) {
                println!("vfat: cannot write everything back: error {}", e);
            }
        }
        true
    }

    fn own_flusher(&self) -> bool {
        true
    }

    fn sync(&self) -> Result<(), i64> {
        // 書き出しのスレッド (暇なら 1 秒ごと) からは、書いてから 5 秒たったものだけ。ディスクのキャッシュは、頼まれたときに出す
        let (fs, since) = (&self.fs, self.fs.since.get());
        let bg = crate::vfs::in_flusher();
        if since != 0 && !(bg && crate::timer::ticks() < since + AGE) {
            let _l = fs.lock();
            fs.commit()?;
        }
        if bg || !fs.cached.replace(false) {
            return Ok(());
        }
        fs.dev.flush().inspect_err(|_| fs.cached.set(true))
    }

    fn read_at(&self, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        let _l = self.fs.lock();
        let e = self.entry().ok_or(-EISDIR)?;
        if e[11] & ATTR_DIR != 0 {
            return Err(-EISDIR);
        }
        let size = u32_at(&e, 28) as usize;
        if off >= size {
            return Ok(0);
        }
        let len = buf.len().min(size - off);
        let chain = self.fs.chain(cluster_of(&e));
        let len = len.min((chain.len() * self.fs.csize).saturating_sub(off));
        self.fs.file_io(&chain, off, len, |base, o, d, n| self.fs.io(base, o, n, |t, r| buf[d..d + n].copy_from_slice(&t[r]), false))?;
        crate::vm::own_read(self.id(), off, &mut buf[..len]);
        Ok(len)
    }

    /// 眠って待つあいだに切りつめられていたら、いまの終わりまで (書くと、また伸びる)
    fn write_page(&self, off: usize, buf: &[u8]) -> Result<(), i64> {
        let _l = self.fs.lock();
        let n = (self.meta().size as usize).saturating_sub(off).min(buf.len());
        self.write_at(off, &buf[..n]).map(|_| ())
    }

    fn write_at(&self, off: usize, buf: &[u8]) -> Result<usize, i64> {
        let _l = self.fs.lock();
        self.fs.check_rw()?;
        // 中身が変わる: ページキャッシュ (vm.rs) にある分を、前と後に捨てる。後では、私有で写して読んだ人の写しも外す (vm::own_changed:
        // 終わりの先から書いたなら、もとの終わりから)
        crate::vm::file_changed(self.id());
        let mut first = off / PGSIZE;
        let r = (|| -> Result<usize, i64> {
        let mut e = self.entry().ok_or(-EISDIR)?;
        if e[11] & ATTR_DIR != 0 {
            return Err(-EISDIR);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        // 4 GiB - 1 まで (そこからは EFBIG)
        let mut end = (off + buf.len()).min(u32::MAX as usize);
        if off >= end {
            return Err(-27); // EFBIG
        }
        let cs = self.fs.csize;
        let (mut have, mut last) = {
            let chain = self.fs.chain(cluster_of(&e));
            (chain.len(), chain.last().copied())
        };
        // 足りないクラスタを足す (まるごと書くところのほかは 0 で埋める)。いっぱいになったら、入る分だけ書く
        let (had, old) = (have, last);
        while have * cs < end {
            let c = match self.fs.alloc(!(have * cs >= off && (have + 1) * cs <= end)) {
                Ok(c) => c,
                Err(x) if x == -ENOSPC && have * cs > off => {
                    end = have * cs;
                    break;
                }
                Err(x) => {
                    // 足した分をもどす
                    if have > had {
                        match old {
                            Some(l) => {
                                let n = self.fs.next(l);
                                self.fs.set_next(l, self.fs.eoc())?;
                                self.fs.free_chain(n)?;
                            }
                            None => self.fs.free_chain(cluster_of(&e))?,
                        }
                    }
                    return Err(x);
                }
            };
            match last {
                Some(l) => self.fs.set_next(l, c)?,
                None => set_cluster(&mut e, c),
            }
            last = Some(c);
            have += 1;
        }
        let buf = &buf[..end - off];
        let chain = self.fs.chain(cluster_of(&e));
        // いまの終わりより先から書くなら、あいだ (もとからあったクラスタの、終わりのあと) を 0 に
        let size = u32_at(&e, 28) as usize;
        first = first.min(size / PGSIZE);
        let hole = off.min(had * cs);
        if hole > size {
            self.fs.file_io(&chain, size, hole - size, |base, o, _, n| self.fs.io(base, o, n, |t, r| t[r].fill(0), true))?;
        }
        self.fs.file_io(&chain, off, buf.len(), |base, o, d, n| self.fs.io(base, o, n, |t, r| t[r].copy_from_slice(&buf[d..d + n]), true))?;
        // 共有で写している人にも (読んだ写し)
        if off > size {
            crate::vm::own_zeroed(self.id(), size, off.min(size.next_multiple_of(PGSIZE)));
        }
        crate::vm::own_wrote(self.id(), off, buf);
        if end > size {
            e[28..32].copy_from_slice(&(end as u32).to_le_bytes());
        }
        e[11] |= ATTR_ARCHIVE;
        stamp_write(&mut e);
        self.save(&e)?;
        Ok(buf.len())
            })();
        crate::vm::own_changed(self.id(), first, (off + buf.len()).div_ceil(PGSIZE).saturating_sub(1));
        r
    }

    /// FAT の大きさは 32 ビット (Linux の fat_fill_super も 0xffffffff)
    fn max_bytes(&self) -> u64 {
        0xffff_ffff
    }

    fn fallocate(&self, mode: u32, off: u64, len: u64, _modified: &dyn Fn() -> Result<(), i64>) -> Result<(), i64> {
        // Linux の fat_fallocate: KEEP_SIZE だけ (場所をとるだけで、見た目は変わらない)。mode 0 は伸ばすだけ
        if mode & !1 != 0 {
            return Err(-EOPNOTSUPP);
        }
        let end = off + len;
        if mode == 0 && end > self.meta().size {
            self.truncate(end as usize)?;
        }
        Ok(())
    }

    fn truncate(&self, len: usize) -> Result<(), i64> {
        let _l = self.fs.lock();
        self.fs.check_rw()?;
        self.fs.commit()?;
        // 中身が変わる: ページキャッシュ (vm.rs) にある分を、前と後に捨てる
        crate::vm::file_changed(self.id());
        let r = (|| -> Result<(), i64> {
        let mut e = self.entry().ok_or(-EISDIR)?;
        if e[11] & ATTR_DIR != 0 {
            return Err(-EISDIR);
        }
        let size = u32_at(&e, 28) as usize;
        if len > size {
            // 伸ばすときは 0 を書く (少しずつ)。しくじったら、もとの大きさに
            let zero = vec![0u8; IO_MAX.min(len - size)];
            let mut at = size;
            while at < len {
                let n = zero.len().min(len - at);
                let r = self.write_at(at, &zero[..n]);
                if r != Ok(n) {
                    let _ = self.truncate(size);
                    return Err(r.err().unwrap_or(-ENOSPC));
                }
                at += n;
            }
            return Ok(());
        }
        // 写しているところから、なくなるページを外す (触れば SIGBUS)。残るページの、終わりの先は 0 に
        crate::vm::drop_file_pages(self.id(), len.div_ceil(PGSIZE), usize::MAX, true);
        crate::vm::own_zeroed(self.id(), len, len.next_multiple_of(PGSIZE));
        let cs = self.fs.csize;
        let chain = self.fs.chain(cluster_of(&e));
        let keep = len.div_ceil(cs);
        if keep == 0 {
            if let Some(&c) = chain.first() {
                self.fs.free_chain(c)?;
            }
            set_cluster(&mut e, 0);
        } else if chain.len() > keep {
            self.fs.free_chain(chain[keep])?;
            self.fs.set_next(chain[keep - 1], self.fs.eoc())?;
        }
        e[28..32].copy_from_slice(&(len as u32).to_le_bytes());
        stamp_write(&mut e);
        self.save(&e)?;
        self.fs.put_dirs()?;
        self.fs.put_fat()
            })();
        crate::vm::own_changed(self.id(), 0, usize::MAX);
        r
    }

    fn readlink(&self) -> Result<String, i64> {
        Err(crate::why::inval())
    }

    fn lookup(&self, name: &str) -> Result<InodeRef, i64> {
        let _l = self.fs.lock();
        let dir = self.check_dir()?;
        if name == "." {
            return Ok(Rc::new(FatNode { fs: self.fs.clone(), slot: self.slot.clone() }));
        }
        let (idx, e, _) = self.fs.find(dir, name)?;
        Ok(self.fs.node(Some(Loc { dir, idx }), e))
    }

    fn readdir(&self) -> Result<Vec<DirEntry>, i64> {
        let _l = self.fs.lock();
        let dir = self.check_dir()?;
        Ok(self
            .fs
            .list(dir)?
            .into_iter()
            .map(|(name, idx, e, _)| DirEntry {
                name,
                ino: self.fs.slots.borrow().get(&(dir, idx)).and_then(|w| w.upgrade()).map_or(loc_ino(Loc { dir, idx }), |s| s.ino),
                mode: if e[11] & ATTR_DIR != 0 { S_IFDIR | 0o755 } else { S_IFREG | 0o755 },
            })
            .collect())
    }

    fn create(&self, name: &str, _mode: u32, node: NewNode) -> Result<InodeRef, i64> {
        let _l = self.fs.lock();
        let dir = self.check_dir()?;
        if self.slot.gone.get().is_some() {
            return Err(-ENOENT);
        }
        if self.fs.find(dir, name).is_ok() {
            return Err(-EEXIST);
        }
        let idx = match node {
            NewNode::File => self.fs.add_entry(dir, name, ATTR_ARCHIVE, 0, 0, None)?,
            NewNode::Dir => {
                let c = self.fs.alloc(true)?;
                let r = (|| {
                    // . と ..
                    let mut dot = [0u8; 32];
                    dot[..11].copy_from_slice(b".          ");
                    dot[11] = ATTR_DIR;
                    set_cluster(&mut dot, c);
                    stamp(&mut dot, crate::timer::epoch_ns() / 1_000_000_000);
                    let mut dotdot = dot;
                    dotdot[..11].copy_from_slice(b"..         ");
                    set_cluster(&mut dotdot, dir);
                    self.fs.write_entry(c, 0, &dot)?;
                    self.fs.write_entry(c, 1, &dotdot)?;
                    self.fs.add_entry(dir, name, ATTR_DIR, c, 0, None)
                })();
                if r.is_err() {
                    self.fs.free_chain(c)?;
                }
                r?
            }
            _ => return Err(-EPERM), // リンクやデバイスは作れない
        };
        self.fs.slot_changed(dir, idx);
        self.fs.commit()?;
        let e = self.fs.read_entry(dir, idx)?.ok_or(-EIO)?;
        Ok(self.fs.node(Some(Loc { dir, idx }), e))
    }

    /// O_TMPFILE (Linux 7.5 の fat_tmpfile): 消したが開いているファイルと同じ姿で始まる。電源が切れると、とったクラスタは、だれのもの
    /// でもないままのこる (消したファイルと同じ: fsck.fat が見つける)
    fn tmpfile(&self, _mode: u32, linkable: bool) -> Result<InodeRef, i64> {
        let _l = self.fs.lock();
        self.check_dir()?;
        self.fs.check_rw()?;
        let mut e = [0u8; 32];
        e[11] = ATTR_ARCHIVE;
        stamp(&mut e, crate::timer::epoch_ns() / 1_000_000_000);
        let slot = Slot { fs: self.fs.clone(), loc: Cell::new(None), ent: Cell::new(e), gone: Cell::new(Some(e)), linkable: Cell::new(linkable), ino: self.fs.free_ino() };
        Ok(Rc::new(FatNode { fs: self.fs.clone(), slot: Rc::new(slot) }))
    }

    /// FAT にはハードリンクがない。O_TMPFILE の、はじめの名前だけ (Linux 7.5 の vfat_link)
    fn link(&self, name: &str, target: &InodeRef) -> Result<(), i64> {
        let _l = self.fs.lock();
        let t = target.as_any().downcast_ref::<FatNode>().ok_or(-EXDEV)?;
        let Some(e) = t.slot.gone.get() else { return Err(-EPERM) };
        if !t.slot.linkable.get() {
            return Err(-ENOENT);
        }
        let dir = self.check_dir()?;
        if self.slot.gone.get().is_some() {
            return Err(-ENOENT);
        }
        // 中身と FAT を先に (名前がディスクにのったときには、できあがっている)
        self.fs.commit()?;
        if self.fs.find(dir, name).is_ok() {
            return Err(-EEXIST);
        }
        let idx = self.fs.add_entry(dir, name, e[11], cluster_of(&e), u32_at(&e, 28), None)?;
        // 日時は、作ったときと書いたときのまま
        let mut ne = self.fs.read_entry(dir, idx)?.ok_or(-EIO)?;
        ne[13..32].copy_from_slice(&e[13..32]);
        self.fs.write_entry(dir, idx, &ne)?;
        self.fs.slot_changed(dir, idx);
        t.slot.gone.set(None);
        t.slot.linkable.set(false);
        t.slot.loc.set(Some(Loc { dir, idx }));
        t.slot.ent.set(ne);
        self.fs.slots.borrow_mut().insert((dir, idx), Rc::downgrade(&t.slot));
        self.fs.commit()
    }

    fn unlink(&self, name: &str, rmdir: bool) -> Result<(), i64> {
        let _l = self.fs.lock();
        self.fs.commit()?;
        let dir = self.check_dir()?;
        let (idx, e, first) = self.fs.find(dir, name)?;
        let is_dir = e[11] & ATTR_DIR != 0;
        if is_dir != rmdir {
            return Err(if is_dir { -EISDIR } else { -ENOTDIR });
        }
        if is_dir && !self.fs.list(cluster_of(&e))?.is_empty() {
            return Err(-ENOTEMPTY);
        }
        self.fs.remove_entries(dir, first, idx)?;
        let open = self.fs.slot_gone(dir, idx, &e);
        self.fs.put_dirs()?;
        // 開いているものは、閉じたときに (Slot の drop)
        if !open {
            self.fs.free_chain(cluster_of(&e))?;
        }
        self.fs.put_fat()
    }

    fn rename(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        let _l = self.fs.lock();
        self.fs.commit()?;
        let dir = self.check_dir()?;
        let nd = newdir.as_any().downcast_ref::<FatNode>().ok_or(-EXDEV)?;
        let ndir = nd.check_dir()?;
        let (idx, e, first) = self.fs.find(dir, old)?;
        if dir == ndir && old == new {
            return Ok(());
        }
        if nd.slot.gone.get().is_some() {
            return Err(-ENOENT);
        }
        // 自分の中へは移せない
        if self.fs.holds(&e, ndir)? {
            return Err(crate::why::inval());
        }
        // 先があれば、そのエントリを書きかえる。なければ、新しいのを作ってから古いのを消す (Linux の vfat_rename も。消して
        // から作ると、作れなかったとき (使えない名前、いっぱい) や、そのあいだに電源が切れたとき、どちらの名前もない)
        let mut gone = None;
        let to = match self.fs.find(ndir, new) {
            Ok((i2, e2, _)) if dir != ndir || i2 != idx => {
                if e2[11] & ATTR_DIR != 0 {
                    if e[11] & ATTR_DIR == 0 {
                        return Err(-EISDIR);
                    }
                    if !self.fs.list(cluster_of(&e2))?.is_empty() {
                        return Err(-ENOTEMPTY);
                    }
                } else if e[11] & ATTR_DIR != 0 {
                    return Err(-ENOTDIR);
                }
                gone = Some(e2);
                Some(i2)
            }
            _ => None,
        };
        let ni = match to {
            Some(i) => i,
            None => self.fs.add_entry(ndir, new, e[11], cluster_of(&e), u32_at(&e, 28), (dir == ndir).then_some(idx))?,
        };
        // 日時はそのまま
        let mut ne = self.fs.read_entry(ndir, ni)?.ok_or(-EIO)?;
        ne[11] = e[11];
        ne[13..32].copy_from_slice(&e[13..32]);
        set_cluster(&mut ne, cluster_of(&e));
        self.fs.write_entry(ndir, ni, &ne)?;
        let open = gone.is_some_and(|g| self.fs.slot_gone(ndir, ni, &g));
        self.fs.slot_moved(dir, idx, ndir, ni, &ne);
        self.fs.put_fat()?;
        self.fs.put_dirs()?;
        self.fs.remove_entries(dir, first, idx)?;
        // ディレクトリを移したら .. を直す
        if dir != ndir {
            self.fs.set_dotdot(&e, ndir)?;
        }
        // 新しい名前がディスクにのってから、置きかえられたものの場所を空ける
        self.fs.put_fat()?;
        self.fs.put_dirs()?;
        if let Some(g) = gone
            && !open
        {
            self.fs.free_chain(cluster_of(&g))?;
        }
        self.fs.put_fat()
    }

    /// RENAME_EXCHANGE (Linux の vfat_rename_exchange): 2 つのエントリの、名前のほか (種類、日時、クラスタ、大きさ) を
    /// 入れかえる。エントリもクラスタもとらないので、いっぱいでもできる
    fn exchange(&self, old: &str, newdir: &InodeRef, new: &str) -> Result<(), i64> {
        let _l = self.fs.lock();
        self.fs.commit()?;
        let dir = self.check_dir()?;
        let ndir = newdir.as_any().downcast_ref::<FatNode>().ok_or(-EXDEV)?.check_dir()?;
        let (ia, a, _) = self.fs.find(dir, old)?;
        let (ib, b, _) = self.fs.find(ndir, new)?;
        if (dir, ia) == (ndir, ib) {
            return Ok(());
        }
        if self.fs.holds(&a, ndir)? || self.fs.holds(&b, dir)? {
            return Err(crate::why::inval());
        }
        // はじめの 11 バイトは短い名前、12 はその大文字小文字の印
        let with = |name: &[u8; 32], what: &[u8; 32]| {
            let mut e = *name;
            e[11] = what[11];
            e[13..].copy_from_slice(&what[13..]);
            e
        };
        let (na, nb) = (with(&a, &b), with(&b, &a));
        self.fs.write_entry(dir, ia, &na)?;
        self.fs.write_entry(ndir, ib, &nb)?;
        self.fs.slots_swapped(Loc { dir, idx: ia }, Loc { dir: ndir, idx: ib }, &na, &nb);
        if dir != ndir {
            self.fs.set_dotdot(&a, ndir)?;
            self.fs.set_dotdot(&b, dir)?;
        }
        self.fs.put_fat()?;
        self.fs.put_dirs()
    }

    fn set_mode(&self, mode: u32) -> Result<(), i64> {
        let _l = self.fs.lock();
        // 書けるかどうかだけを読み取り専用の印に
        if let Some(mut e) = self.entry() {
            if mode & 0o222 == 0 { e[11] |= ATTR_RO } else { e[11] &= !ATTR_RO }
            self.save(&e)?;
        }
        Ok(())
    }

    fn set_owner(&self, uid: Option<u32>, gid: Option<u32>) -> Result<(), i64> {
        // 持ち主はない (root のものとして見せる)
        if uid.is_some_and(|u| u != 0) || gid.is_some_and(|g| g != 0) {
            return Err(-EPERM);
        }
        Ok(())
    }

    fn set_mtime(&self, ns: u64) -> Result<(), i64> {
        let _l = self.fs.lock();
        if let Some(mut e) = self.entry() {
            let (date, time) = fat_datetime(ns / 1_000_000_000);
            e[22..24].copy_from_slice(&time.to_le_bytes());
            e[24..26].copy_from_slice(&date.to_le_bytes());
            self.save(&e)?;
        }
        Ok(())
    }

    fn statfs(&self) -> [u8; 120] {
        // 閉じたばかりの、消したファイルの分も空きに (だれかがロックの中なら、その人が空ける)
        if self.fs.depth.get() == 0 {
            drop(self.fs.lock());
        }
        let bs = self.fs.csize as u64;
        statfs_bytes(MSDOS_SUPER_MAGIC, bs, self.fs.clusters as u64, self.fs.free_count(), 0, 0)
    }
}

fn stamp_write(e: &mut [u8; 32]) {
    let (date, time) = fat_datetime(crate::timer::epoch_ns() / 1_000_000_000);
    e[22..24].copy_from_slice(&time.to_le_bytes());
    e[24..26].copy_from_slice(&date.to_le_bytes());
    e[18..20].copy_from_slice(&date.to_le_bytes());
}
