// ディスク: virtio-blk (QEMU virt) か NVMe (PCI の、UEFI の機械のディスク) か SD カード (ラズパイ)、あとから足す USB の
// ストレージ (usbstor.rs。root をそこに置いてもよい)。パーティション表を読んで、
//   root: ext の区画 (GPT の Linux root / Linux filesystem、MBR の 0x83)
//   boot: FAT の区画 (GPT の EFI System Partition、MBR の 0x0b / 0x0c / 0x0e / 0xef)
// を決める。root= で root の区画を選べる (systemd-boot などの loader entry と同じ書き方):
//   root=/dev/vda2, root=/dev/nvme0n1p2, root=/dev/mmcblk0p2      番号
//   root=PARTUUID=<GPT の区画の GUID>        MBR なら PARTUUID=<ディスクの署名 8 桁>-<番号 2 桁>
//   root=UUID=<ext の UUID>                  (blkid の UUID)
//   root=/dev/sda2                           USB のストレージ (PARTUUID と UUID も、はじめのディスクになければ USB を見る)
// 表がなく、ディスク全体が ext なら、それが root。
use crate::cell::Early;
use crate::ptable::{self, Info, Kind};
use crate::{nvme, sd, virtio_blk};
use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicU64, Ordering};

pub const SECTOR: usize = 512;
const EBUSY: i64 = 16;
const ENXIO: i64 = 6;

#[derive(Clone, Copy, PartialEq)]
enum Dev {
    Virtio,
    Nvme,
    Sd,
}

/// ディスクの中の書きこみのキャッシュに、まだ出していない書きがあるか (ドライバが 1 つずつ持つ)
pub struct Unflushed {
    /// 終わった書きの数と、そのうち、終わった flush に入っているもの
    written: u64,
    flushed: u64,
    /// flush が出ているか
    out: bool,
}

impl Unflushed {
    pub const fn new() -> Unflushed {
        Unflushed { written: 0, flushed: 0, out: false }
    }

    /// 書きが 1 つ終わった (しくじっても)。終わる前に出た flush には入らない
    pub fn wrote(&mut self) {
        self.written += 1;
    }
}

/// ここまでに終わった書きを、ディスクのキャッシュから出す。state はドライバの Unflushed (待つあいだに外れれば Err)、issue は flush
/// のコマンドを 1 つ出して終わるまで待つもの。出すものがなければ何もしない。ほかの人の flush が出ているあいだに来たら、終わるのを
/// 待つ (それは自分の書きより前に出たかもしれないので、すぐ済んだとは言えない)。待っているあいだに次の人の flush に自分の分も入って
/// 終われば、自分は出さない (Linux の blk-flush.c が、いっしょに来た flush を 1 つにするのと同じ)。出したら true
pub fn flush_cache<'a>(state: impl Fn() -> Result<&'a mut Unflushed, i64>, sleep: bool, issue: impl FnOnce() -> Result<(), i64>) -> Result<bool, i64> {
    let s = state()?;
    let (upto, chan) = (s.written, s as *const Unflushed as usize);
    while sleep && state()?.out && state()?.flushed < upto {
        crate::proc::sleep_io(chan);
    }
    let s = state()?;
    if s.flushed >= upto {
        return Ok(false);
    }
    let (at, first) = (s.written, !s.out);
    s.out = true;
    let r = issue();
    if let Ok(s) = state() {
        if r.is_ok() {
            s.flushed = s.flushed.max(at);
        }
        if first {
            s.out = false;
        }
    }
    crate::proc::wakeup(chan);
    r.map(|_| true)
}

/// ディスクの形 (Linux の queue_limits のうち ioctl と /sys の queue/ に見えるもの)。大きさはバイト、数はセクタ
/// (512 バイト)。virtio-blk は設定から (virtio_blk::read_limits)、ほかは論理ブロックの大きさだけ
#[derive(Clone, Copy)]
pub struct Limits {
    /// logical_block_size、physical_block_size、alignment_offset、io_min、io_opt
    pub logical: u32,
    pub physical: u32,
    pub align: u32,
    pub io_min: u32,
    pub io_opt: u32,
    /// 1 つの要求の中身のかたまりの数の上限 (max_segments) と、出せる要求の数 (タグの数: queue_depth)
    pub segments: u32,
    pub depth: u32,
    /// discard_granularity、1 つの捨てる要求のセクタ数の上限、範囲の数の上限 (捨てられなければみな 0)
    pub discard_gran: u32,
    pub discard_max: u32,
    pub discard_segs: u32,
    /// 1 つの 0 にする要求のセクタ数の上限 (できなければ 0)
    pub zeroes_max: u32,
    /// ディスクの言う (cylinders, heads, sectors) (virtio-blk の GEOMETRY)
    pub geometry: Option<(u16, u8, u8)>,
    /// 中身のメモリのそろえ - 1 (dma_alignment: 既定は論理ブロック、NVMe は 4 バイト)
    pub dma_align: u32,
    /// max_integrity_segments (NVMe の PCIe は 1) と virt_boundary_mask (SGL のない NVMe はページ - 1)
    pub integrity_segs: u32,
    pub virt_boundary: u32,
    /// 0 にするときに放してよいセクタ数の上限 (max_hw_wzeroes_unmap_sectors: NVMe の DEAC)
    pub zeroes_unmap: u32,
    /// ちぎれずに書ける大きさ (Linux の BLK_FEAT_ATOMIC_WRITES と atomic_write_hw_*。できなければ None)
    pub atomic: Option<AtomicHw>,
}

/// ドライバの言う、ちぎれずに書ける大きさ (バイト: Linux の queue_limits の atomic_write_hw_max、_boundary、_unit_min、
/// _unit_max。境は 0 ならなし)
#[derive(Clone, Copy)]
pub struct AtomicHw {
    pub max: u32,
    pub boundary: u32,
    pub unit_min: u32,
    pub unit_max: u32,
}

/// ブロックの層がたしかめた、ちぎれずに書ける大きさ (バイト: queue/atomic_write_max_bytes、_unit_min_bytes、
/// _unit_max_bytes、_boundary_bytes。statx の STATX_WRITE_ATOMIC と RWF_ATOMIC の決まり)
#[derive(Clone, Copy)]
pub struct Atomic {
    pub max: u32,
    pub unit_min: u32,
    pub unit_max: u32,
    pub boundary: u32,
    /// 区画がこれにそろって始まらなければ、その区画ではできない (Linux の blk_atomic_write_start_sect_aligned)
    align: u32,
}

impl Limits {
    pub const fn of(logical: u32) -> Limits {
        Limits {
            logical,
            physical: logical,
            align: 0,
            io_min: logical,
            io_opt: 0,
            segments: 1,
            depth: 1,
            discard_gran: 0,
            discard_max: 0,
            discard_segs: 0,
            zeroes_max: 0,
            geometry: None,
            dma_align: logical - 1,
            integrity_segs: 0,
            virt_boundary: 0,
            zeroes_unmap: 0,
            atomic: None,
        }
    }
}

/// 区画 (始まりのセクタ、セクタ数、番号。番号 0 はディスク全体) と、のっているディスク (0 は根のディスク、ほかは
/// add_disk で足したディスクの番号 + 1)
#[derive(Clone, Copy, PartialEq)]
pub struct Part {
    pub start: u64,
    pub len: u64,
    pub num: usize,
    pub disk: u8,
}

// 起動のとき (fs::init) に見つけて、あとは読むだけ
static DEV: Early<Option<Dev>> = Early::new(None);
static ROOT: Early<Part> = Early::new(Part { start: 0, len: u64::MAX, num: 0, disk: 0 });
static BOOT: Early<Option<Part>> = Early::new(None);
/// 見つけた区画 (/dev の vda1 など)。番号 0 はディスク全体 (大きさがわかるときだけ)。表を読みなおすと変わる (rescan)
static PARTS: crate::cell::Bkl<alloc::vec::Vec<Part>> = crate::cell::Bkl::new(alloc::vec::Vec::new());
/// PARTS と同じ並びの、PARTUUID など
static INFO: crate::cell::Bkl<alloc::vec::Vec<Info>> = crate::cell::Bkl::new(alloc::vec::Vec::new());

/// /dev のブロックデバイスの major (Linux の virtblk と mmcblk、NVMe は blkext: 区画も 259 で、minor は 0 がディスク、
/// 区画は見つけた順 (Linux の blk_alloc_ext_minor。区画の番号と同じになる))
const VD_MAJOR: u32 = 254;
const MMC_MAJOR: u32 = 179;
const BLKEXT_MAJOR: u32 = 259;
const NVME_MAJOR: u32 = BLKEXT_MAJOR;

fn major(d: Dev) -> u32 {
    match d {
        Dev::Virtio => VD_MAJOR,
        Dev::Nvme => NVME_MAJOR,
        Dev::Sd => MMC_MAJOR,
    }
}

/// ディスクのルート (起動のとき: main.rs から fs::init へ。Linux の init/do_mounts.c の mount_root): ディスクを起こし、区画の
/// ノード (/dev/vda、/dev/vda1 ...) を置き (fs::add_dev)、root の区画の ext2 / ext4 と、FAT の boot の区画を読む
pub fn mount_root() -> Option<crate::fs::DiskRoot> {
    // ブロックデバイスのノードを開くもの (Linux の register_blkdev)
    crate::file::register_blkdev(VD_MAJOR, |mi, fl| open_dev(VD_MAJOR, mi, fl));
    crate::file::register_blkdev(MMC_MAJOR, |mi, fl| open_dev(MMC_MAJOR, mi, fl));
    crate::file::register_blkdev(BLKEXT_MAJOR, |mi, fl| open_dev(BLKEXT_MAJOR, mi, fl));
    let found = init();
    parts().iter().for_each(add_node);
    if !found {
        if DEV.val().is_some() {
            println!("fs: no root on the disk, using initramfs");
        }
        return None;
    }
    match crate::extfs::ExtFs::mount() {
        Ok(fs) => {
            let boot = boot().map(|p| crate::vfat::FatFs::mount(p).map(|b| (b.root(), part_name(&p), b.kind())));
            Some(crate::fs::DiskRoot { root: fs.root(), dev: name(), kind: fs.kind(), boot })
        }
        Err(e) => {
            println!("fs: disk not usable ({}), using initramfs", e);
            None
        }
    }
}

pub fn parts() -> alloc::vec::Vec<Part> {
    PARTS.get().clone()
}

/// 区画のノードを /dev に置く、消す
fn add_node(p: &Part) {
    let (ma, mi) = dev_of_part(p);
    crate::fs::add_dev(part_name(p).trim_start_matches("/dev/"), if p.disk == 0 { 0o660 } else { 0o600 }, true, ma, mi);
}

fn remove_node(p: &Part) {
    let (ma, mi) = dev_of_part(p);
    crate::fs::remove_dev(part_name(p).trim_start_matches("/dev/"), true, ma, mi);
}

/// 区画の (major, minor)。minor は区画の番号 (足したディスクは、そのディスクの minor から)。ディスクの minor (sd と vd は 16、mmc は 8)
/// に入らない番号のものは blkext に (Linux の blk_alloc_ext_minor は空いている番号を。ここではディスクと区画の番号から)
pub fn dev_of_part(p: &Part) -> (u32, u32) {
    let (major, first) = match gendisk(p.disk) {
        Some(g) => (g.major, g.first_minor),
        None => (DEV.val().map_or(VD_MAJOR, major), 0),
    };
    let minors = if major == MMC_MAJOR { 8 } else { 16 };
    if p.num >= minors && major != BLKEXT_MAJOR { (BLKEXT_MAJOR, (p.disk as u32) << 8 | p.num as u32) } else { (major, first + p.num as u32) }
}

/// /dev のノードの (major, minor) の区画
pub fn part_of_dev(ma: u32, mi: u32) -> Option<Part> {
    parts().into_iter().chain(gendisks().flat_map(|(_, g)| g.parts.clone())).find(|p| dev_of_part(p) == (ma, mi))
}

// ---- あとから足すディスク (USB のストレージ: usbstor.rs。Linux の add_disk と del_gendisk) ----

/// 足したディスクの捨てる関数 (Gendisk の discard)
pub type Discard = fn(usize, u64, u64, u64, u64) -> Result<u64, i64>;

/// sd の major (Linux の SCSI_DISK0_MAJOR)。ディスクごとに 16 の minor (区画は 15 まで)
pub const SD_MAJOR: u32 = 8;

/// ディスクの字の名前: sda …… sdz、sdaa (Linux の sd_format_disk_name、virtblk_name_format)
pub fn disk_letters(kind: &str, mut i: u32) -> String {
    let mut s = alloc::vec![(b'a' + (i % 26) as u8) as char];
    while i >= 26 {
        i = i / 26 - 1;
        s.push((b'a' + (i % 26) as u8) as char);
    }
    kind.chars().chain(s.into_iter().rev()).collect()
}

/// 次の sdX の番号 (いちばん小さい空き。USB のストレージと SATA で分けあう)
pub fn next_sd() -> u32 {
    let used = |i: u32| DISKS.get().iter().flatten().any(|g| g.major == SD_MAJOR && g.first_minor == i * 16);
    (0..).find(|&i| !used(i)).unwrap_or(0)
}

/// 足したディスク: 名前 (sda)、番号、区画 (parts[0] はディスク全体) と、ドライバの読み書き (key はドライバのディスク)
pub struct Gendisk {
    pub name: String,
    pub major: u32,
    pub first_minor: u32,
    pub ro: bool,
    pub parts: alloc::vec::Vec<Part>,
    pub key: usize,
    /// 終わりの bool は、眠って待ってよいか (だめなら回って)
    pub read: fn(usize, u64, &mut [u8], bool) -> Result<(), i64>,
    pub write: fn(usize, u64, &[u8], bool) -> Result<(), i64>,
    /// pages (ページのキャッシュのページ。each バイトずつ) へじかに、つづけて読む・つづけて書く (さいごの 2 つは、書くか、眠ってよいか)
    pub pages: fn(usize, u64, &[*mut u8], usize, bool, bool) -> Result<(), i64>,
    /// 書きこみのキャッシュをディスクへ
    pub flush: fn(usize, bool) -> Result<(), i64>,
    /// 捨てる (始まり、セクタ数、1 つのコマンドの上限 (0 は装置のもの)、かたまりのセクタ数、眠ってよいか)。出したコマンドの数を
    pub discard: Option<Discard>,
    /// 書けなくした区画 (番号のビット。0 はディスク全体: BLKROSET と、aios.disks=root の守り)
    pub ro_set: u32,
    /// 書きこみのキャッシュがある
    pub wce: bool,
    /// 区画ごとの読み書きの数 (IO と同じ形: [番号] = 読んだ回数、セクタ、ms、書いた回数、セクタ、ms、捨てた回数、セクタ、
    /// ms、flush の回数、ms)
    pub io: alloc::vec::Vec<[u64; NSTAT]>,
    /// queue/ に見せるドライバの決めるもの (blkqueue.rs: 先読み、要求の大きさ、タグの数など)
    pub hw: crate::blkqueue::Hw,
    /// ディスクの通し番号 (Linux の diskseq: 根のディスクが 1、足すたびに 1 つ進む)
    pub seq: u64,
    /// parts と同じ並びの、PARTUUID など
    pub info: alloc::vec::Vec<Info>,
    /// 外した (Linux の del_gendisk のあと: /dev と /proc/partitions から消え、読み書きは EIO、ディスク全体の大きさは
    /// 0)。開いている数 (BlockFile とマウントの DiskRef) が 0 になったら放し、ドライバの release (key) を呼ぶ (Linux
    /// の sd_free_disk: sd とホストの番号はそこまで空かない)
    pub dead: bool,
    /// ファイルシステムが使うあいだだけのもの (FsDisk::node): /dev にも表にも出さない。中は、書いたものを数えるディスク (io_disk)
    pub hidden: Option<u8>,
    /// ディスクの中のキャッシュにあった書きが、電気といっしょに消えた回数 (writes_lost)
    pub lost: u32,
    pub opens: usize,
    pub release: fn(usize),
}

static DISKS: crate::cell::Bkl<alloc::vec::Vec<Option<Gendisk>>> = crate::cell::Bkl::new(alloc::vec::Vec::new());
static DISKSEQ: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(2);

/// 足したディスク (Part の disk の番号から)
pub fn gendisk(disk: u8) -> Option<&'static mut Gendisk> {
    DISKS.get().get_mut((disk as usize).checked_sub(1)?)?.as_mut()
}

/// 足したディスク (番号と中身。外したものと、区画表を読んでいる途中のものはのぞく)
pub fn gendisks() -> impl Iterator<Item = (u8, &'static Gendisk)> {
    DISKS.get().iter().enumerate().filter_map(|(i, g)| Some((i as u8 + 1, g.as_ref().filter(|g| !g.dead && !g.parts.is_empty())?)))
}

/// ディスクを外す (Linux の del_gendisk): /dev のノードを消し、だれも開いていなければ放す
pub fn del_disk(disk: u8) {
    let Some(g) = gendisk(disk) else { return };
    g.dead = true;
    GONE[disk as usize / 64].fetch_or(1 << (disk % 64), core::sync::atomic::Ordering::Relaxed);
    g.parts.clone().iter().for_each(remove_node);
    if g.opens == 0 {
        free_disk(disk);
    }
}

/// ディスクの中のキャッシュにあった書きが消えた (つながりが切れて、もどったとき: usbstor.rs の power_lost)
pub fn writes_lost(disk: u8) {
    let Some(g) = gendisk(disk) else { return };
    if disk == root().disk && g.lost == 0 {
        println!("block: {}: the root file system stays as its last commit from now on (fsync says EIO): please reboot", g.name);
    } else if OPENS.get().iter().any(|o| o.0 == disk && o.2) {
        println!("block: {}: the file system on it stays as its last commit from now on (fsync says EIO): please unmount it and mount it again", g.name);
    }
    g.lost += 1;
}

/// 外したディスクの印 (del_disk から free_disk まで。gendisk の dead を、ロックなしで見る)
static GONE: [core::sync::atomic::AtomicU64; 4] = [const { core::sync::atomic::AtomicU64::new(0) }; 4];

fn free_disk(disk: u8) {
    let Some(g) = DISKS.get().get_mut(disk as usize - 1).and_then(Option::take) else { return };
    crate::blkqueue::forget(g.seq);
    crate::blkcg::forget(io_number(disk));
    GONE[disk as usize / 64].fetch_and(!(1 << (disk % 64)), core::sync::atomic::Ordering::Relaxed);
    (g.release)(g.key);
}

/// 開いている区画 (ディスク、番号、ひとりじめか): Linux の bd_openers と bd_holder
static OPENS: crate::cell::Bkl<alloc::vec::Vec<(u8, usize, bool)>> = crate::cell::Bkl::new(alloc::vec::Vec::new());

/// 開いたディスクの参照 (Linux の blkdev_get_by_dev が gendisk をつかむ。根のディスク (0) は放さないので、区画だけを数える)
pub struct DiskRef(u8, usize, bool);

impl DiskRef {
    /// alone なら、ひとりじめ (open の O_EXCL、マウント): もうだれかがひとりじめしていれば EBUSY (Linux の bd_prepare_to_claim)
    pub fn new(p: &Part, alone: bool) -> Result<DiskRef, i64> {
        if alone && claimed(p) {
            return Err(-EBUSY);
        }
        if let Some(g) = gendisk(p.disk) {
            g.opens += 1;
        }
        OPENS.get().push((p.disk, p.num, alone));
        Ok(DiskRef(p.disk, p.num, alone))
    }
}

/// ファイルシステム (extfs) の乗っている区画。根のものは、いつもひとりじめ (part_busy)、ほかはこれが落ちるまで
pub struct FsDisk {
    p: Part,
    /// マウントしたときの、書きの消えた回数 (Gendisk::lost)
    lost: u32,
    /// マウントのとちゅうの読み書きを、眠って待ってよい: 根のものは、まだだれもいない起動のとちゅう。ほかは、だれかのシステム
    /// コールの中 (遅いディスクの長い再生のあいだも、ほかの人は動ける)
    nap: bool,
    _hold: Option<DiskRef>,
}

impl core::ops::Deref for FsDisk {
    type Target = Part;
    fn deref(&self) -> &Part {
        &self.p
    }
}

/// p への 1 つの書き出しが、並べて出してよい書きの数 (blkq::many と、swap.rs の kswapd)。並べられないディスク (USB の BOT、SD、キューのない
/// SATA) と、ファイルに載っているもの (loop) は 1
pub fn lanes(p: &Part) -> usize {
    if on_file(p) || p.disk == 0 && dev() == Ok(Dev::Sd) {
        return 1;
    }
    crate::blkq::lanes(queue_hw(p.disk).depth)
}

impl FsDisk {
    pub fn root() -> FsDisk {
        FsDisk { p: root(), lost: 0, nap: false, _hold: None }
    }

    /// 番号 bd のブロック装置。書けるマウントなのに書けない装置は EACCES、だれかがひとりじめしていれば EBUSY、なければ ENXIO
    pub fn open(bd: (u32, u32), ro: bool) -> Result<FsDisk, i64> {
        let d = match part_of_dev(bd.0, bd.1) {
            Some(p) => FsDisk::new(p)?,
            None => FsDisk::node(bd, ro)?,
        };
        if !ro && read_only(&d) {
            return Err(-13);
        }
        crate::blkq::hire(d.lanes());
        Ok(d)
    }

    fn new(p: Part) -> Result<FsDisk, i64> {
        let hold = DiskRef::new(&p, true)?;
        Ok(FsDisk { p, lost: gendisk(p.disk).map_or(0, |g| g.lost), nap: true, _hold: Some(hold) })
    }

    /// 区画の表にないブロック装置 (loop) を、開いた口から
    fn node(bd: (u32, u32), ro: bool) -> Result<FsDisk, i64> {
        type Ops = alloc::rc::Rc<dyn crate::file::FileOps>;
        fn on(key: usize, sleep: bool, f: impl FnOnce(&Ops) -> Result<(), i64>) -> Result<(), i64> {
            // SAFETY: key は下で Box::into_raw したもの。release まで返さない
            let o = unsafe { &*(key as *const Ops) };
            if sleep { f(o) } else { crate::proc::awake(|| f(o)) }
        }
        fn whole(r: Result<usize, i64>, n: usize) -> Result<(), i64> {
            if r? == n { Ok(()) } else { Err(-5) }
        }
        fn at(sector: u64) -> usize {
            sector as usize * SECTOR
        }
        let flags = crate::file::O_EXCL | if ro { crate::file::O_RDONLY } else { crate::file::O_RDWR };
        let crate::file::Kind::Ops(o) = crate::file::open_blkdev(bd.0, bd.1, flags)? else { return Err(-6) };
        let Some(((dev_ro, logical), size)) = o.bdev().zip(o.size()) else { return Err(-6) };
        let under = o.under().map_or(crate::blkcg::NO_DISK, io_disk_of);
        let k = DISKS.get().iter().position(Option::is_none).unwrap_or(DISKS.get().len());
        let disk = u8::try_from(k + 1).map_err(|_| -EBUSY)?;
        let hw = crate::blkqueue::Hw {
            rotational: false,
            add_random: false,
            wc: true,
            fua: false,
            max_hw_sectors: 2560,
            logical,
            physical: logical,
            io_min: logical,
            io_opt: 0,
            discard_gran: 0,
            discard_max: 0,
            wzeroes_unmap: 0,
            depth: 128,
            timeout_ms: None,
        };
        let g = Gendisk {
            name: o.describe().trim_start_matches("/dev/").into(),
            major: bd.0,
            first_minor: bd.1,
            ro: dev_ro,
            parts: alloc::vec![],
            key: alloc::boxed::Box::into_raw(alloc::boxed::Box::new(o)) as usize,
            read: |k, s, b, sleep| on(k, sleep, |o| whole(o.read_at(at(s), b), b.len())),
            write: |k, s, b, sleep| on(k, sleep, |o| whole(o.write_at(at(s), b), b.len())),
            pages: |k, s, pages, each, write, sleep| {
                on(k, sleep, |o| {
                    pages.iter().enumerate().try_for_each(|(i, &p)| {
                        // SAFETY: pages はみな、呼ぶ人の each バイト
                        let b = unsafe { core::slice::from_raw_parts_mut(p, each) };
                        let pos = at(s) + i * each;
                        whole(if write { o.write_at(pos, b) } else { o.read_at(pos, b) }, each)
                    })
                })
            },
            flush: |k, sleep| on(k, sleep, |o| o.fsync()),
            discard: None,
            ro_set: 0,
            wce: true,
            info: alloc::vec![],
            io: alloc::vec![[0; NSTAT]],
            hw,
            seq: DISKSEQ.fetch_add(1, core::sync::atomic::Ordering::Relaxed),
            dead: false,
            hidden: Some(under),
            lost: 0,
            opens: 0,
            // SAFETY: key は上で Box::into_raw したもので、release は 1 度だけ
            release: |k| drop(unsafe { alloc::boxed::Box::from_raw(k as *mut Ops) }),
        };
        if k == DISKS.get().len() {
            DISKS.get().push(None);
        }
        DISKS.get()[k] = Some(g);
        FsDisk::new(Part { start: 0, len: size as u64 / SECTOR as u64, num: 0, disk })
    }

    /// もう外されたか (Linux の bdev_mark_dead から s_op->shutdown): その上のものは、何をしても EIO
    // [lockless]
    pub fn gone(&self) -> bool {
        GONE[self.p.disk as usize / 64].load(core::sync::atomic::Ordering::Relaxed) >> (self.p.disk % 64) & 1 != 0
    }

    /// マウントのとちゅうの読み、書き、flush (nap)
    pub fn first_read(&self, sector: u64, buf: &mut [u8]) -> Result<(), i64> {
        if self.nap { read_wait(&self.p, sector, buf) } else { read(&self.p, sector, buf) }
    }

    pub fn first_write(&self, sector: u64, buf: &[u8]) -> Result<(), i64> {
        self.write(sector, buf, self.nap)
    }

    pub fn may_nap(&self) -> bool {
        self.nap
    }

    /// flush。マウントしてから書きの消えたディスクは、マウントしなおすまで EIO: 1 度だけしくじると、次のコミットが、消えた書きのある
    /// ままジャーナルの頭を進めてしまう
    pub fn flush(&self, sleep: bool) -> Result<(), i64> {
        if gendisk(self.p.disk).is_some_and(|g| g.lost != self.lost) {
            return Err(-5);
        }
        flush(&self.p, sleep)
    }

    pub fn lanes(&self) -> usize {
        lanes(&self.p)
    }

    /// 書く。sleep なら眠って待つ (眠って書く書き出し: extfs の flush_sleeping。buf はそのあいだ呼ぶ側のもの)
    pub fn write(&self, sector: u64, buf: &[u8], sleep: bool) -> Result<(), i64> {
        if sleep { write_wait(&self.p, sector, buf) } else { write(&self.p, sector, buf) }
    }
}

/// 区画 p を、だれかがひとりじめしているか。ディスク全体なら、そのどれかの区画を、区画なら、ディスク全体をひとりじめしているときも
/// (Linux の bd_may_claim)
pub fn claimed(p: &Part) -> bool {
    part_busy(p) || lists(p.disk).is_some_and(|(l, _)| l.iter().any(|q| (p.num == 0) != (q.num == 0) && part_busy(q)))
}

/// ディスクの区画 (はじめはディスク全体) と、その PARTUUID など
fn lists(disk: u8) -> Option<(&'static mut alloc::vec::Vec<Part>, &'static mut alloc::vec::Vec<Info>)> {
    if disk == 0 { Some((PARTS.get(), INFO.get())) } else { gendisk(disk).map(|g| (&mut g.parts, &mut g.info)) }
}

fn disk_parts(disk: u8) -> alloc::vec::Vec<Part> {
    lists(disk).map(|(l, _)| l.clone()).unwrap_or_default()
}

/// 区画の uevent の終わり (Linux の part_uevent の PARTNAME と PARTUUID)
pub fn uevent_info(p: &Part) -> String {
    let i = lists(p.disk).and_then(|(l, i)| i.get(l.iter().position(|q| q.num == p.num)?)).filter(|_| p.num != 0);
    let line = |k: &str, v: &str| if v.is_empty() { String::new() } else { format!("{}={}\n", k, v) };
    i.map_or(String::new(), |i| line("PARTNAME", &i.name) + &line("PARTUUID", &i.uuid))
}

impl Drop for DiskRef {
    fn drop(&mut self) {
        let l = OPENS.get();
        if let Some(i) = l.iter().position(|o| *o == (self.0, self.1, self.2)) {
            l.swap_remove(i);
        }
        let Some(g) = gendisk(self.0) else { return };
        g.opens = g.opens.saturating_sub(1);
        if (g.dead || g.hidden.is_some()) && g.opens == 0 {
            free_disk(self.0);
        }
    }
}

/// ディスクを足す: sectors セクタのディスクの区画表 (MBR か GPT) を読み、/dev にディスクと区画のノードを置く。Part の
/// disk の番号
pub fn add_disk(mut g: Gendisk, sectors: u64) -> u8 {
    let k = DISKS.get().iter().position(Option::is_none).unwrap_or_else(|| {
        DISKS.get().push(None);
        DISKS.get().len() - 1
    });
    let disk = k as u8 + 1;
    // 根のディスクと決まるまでは書かせない (init が root の区画を見つけたら外す)
    g.ro_set = !write_all() as u32;
    g.seq = DISKSEQ.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    if g.major == BLKEXT_MAJOR {
        // blkext の番号は、ディスクの番号 (上の 12 ビット) と区画の番号から (dev_of_part)
        g.first_minor = (disk as u32) << 8;
    }
    let (read, key, seq, spl) = (g.read, g.key, g.seq, (g.hw.logical as usize / SECTOR) as u64);
    // 区画表を読むあいだに眠ることがあるので、場所と番号を先にとる (読みおわるまで、区画はなし)
    DISKS.get()[k] = Some(g);
    // 起動のときは、まだ眠れる人がいない
    let sleep = crate::proc::try_current().is_some();
    let found = ptable::scan(&|s, b| read(key, s, b, sleep), sectors, spl).unwrap_or_default();
    let Some(g) = gendisk(disk).filter(|g| g.seq == seq) else { return disk };
    g.parts = alloc::vec![Part { start: 0, len: sectors, num: 0, disk }];
    g.info = alloc::vec![Info::NONE];
    set_parts(disk, found);
    disk_parts(disk).iter().for_each(add_node);
    disk
}

/// ディスクの区画を found に (ディスク全体はそのまま)
fn set_parts(disk: u8, found: alloc::vec::Vec<ptable::Found>) {
    let Some((parts, info)) = lists(disk) else { return };
    parts.truncate(1);
    info.truncate(1);
    for f in found {
        parts.push(Part { start: f.start, len: f.len, num: f.num, disk });
        info.push(f.info);
    }
    count_room(disk);
}

/// 読み書きを数えるところを、いちばん大きな番号まで (根のディスクのものは、はじめからある: IO)。数は、区画を作りなおしてもつづける
fn count_room(disk: u8) {
    let Some(g) = gendisk(disk) else { return };
    let n = g.parts.iter().map(|p| p.num).max().unwrap_or(0) + 1;
    if g.io.len() < n {
        g.io.resize(n, [0; NSTAT]);
    }
}

// ---- 区画の表の読みなおし (Linux の block/ioctl.c の BLKRRPART と BLKPG、block/partitions/core.c) ----

/// ディスクの区画をだれかが使っているか (Linux の open_partitions: 開いているか、マウント、スワップ)
fn parts_open(disk: u8) -> bool {
    disk_parts(disk).iter().any(|p| p.num != 0 && part_open(p))
}

fn part_open(p: &Part) -> bool {
    OPENS.get().iter().any(|o| (o.0, o.1) == (p.disk, p.num)) || part_busy(p)
}

/// 表を読みなおして、区画を作りなおす (BLKRRPART)。どれかの区画を使っているか、ディスク全体をほかの人がひとりじめして (mine でなく)
/// いれば EBUSY
fn rescan(disk: u8, mine: bool) -> Result<(), i64> {
    let whole = disk_parts(disk).first().copied().filter(|p| p.num == 0 && p.len != 0).ok_or(-ENXIO)?;
    let busy = || parts_open(disk) || !mine && part_busy(&whole);
    if busy() {
        return Err(-EBUSY);
    }
    let seq = gendisk(disk).map(|g| g.seq);
    let spl = (limits(&whole).logical as usize / SECTOR) as u64;
    let r = ptable::scan(&|s, b| part_read(&whole, s, b, true), whole.len, spl);
    // 読むあいだに、ディスクが外れたり、だれかが使いはじめたりしたかもしれない
    if gendisk(disk).map(|g| g.seq) != seq || gendisk(disk).is_some_and(|g| g.dead) {
        return Err(-ENXIO);
    }
    if busy() {
        return Err(-EBUSY);
    }
    // 区画ごとの BLKROSET は、区画といっしょになくなる
    match gendisk(disk) {
        Some(g) => g.ro_set &= 1,
        None => drop(RO0.fetch_and(1, Ordering::Relaxed)),
    }
    let old = disk_parts(disk);
    let (found, r) = r.map_or_else(|e| (alloc::vec::Vec::new(), Err(e)), |f| (f, Ok(())));
    set_parts(disk, found);
    let new = disk_parts(disk);
    old.iter().filter(|p| p.num != 0 && !new.iter().any(|q| q.num == p.num)).for_each(remove_node);
    new.iter().filter(|p| p.num != 0 && !old.iter().any(|q| q.num == p.num)).for_each(add_node);
    r
}

const BLKPG_ADD_PARTITION: i32 = 1;
const BLKPG_DEL_PARTITION: i32 = 2;
const BLKPG_RESIZE_PARTITION: i32 = 3;

/// 区画を 1 つ、足す、消す、大きさを変える (BLKPG: partx、resizepart、sfdisk。ディスクの上の表は変えない)。at は (始まり, 長さ)、
/// バイトで
fn change_part(disk: u8, op: i32, num: i32, at: (i64, i64)) -> Result<(), i64> {
    let (all, info) = lists(disk).ok_or(-ENXIO)?;
    let whole = *all.first().filter(|p| p.num == 0).ok_or(-ENXIO)?;
    let num = usize::try_from(num).ok().filter(|&n| n > 0).ok_or_else(crate::why::inval)?;
    let i = all.iter().position(|p| p.num == num);
    if op == BLKPG_DEL_PARTITION {
        let i = i.ok_or(-ENXIO)?;
        if part_open(&all[i]) {
            return Err(-EBUSY);
        }
        info.remove(i);
        remove_node(&all.remove(i));
        return Ok(());
    }
    let lbs = limits(&whole).logical as i64;
    let (start, len) = at;
    if start < 0 || len <= 0 || start.checked_add(len).is_none_or(|e| e as u64 > whole.len * SECTOR as u64) || (start | len) & (lbs - 1) != 0 {
        return Err(crate::why::inval());
    }
    let p = Part { start: start as u64 / SECTOR as u64, len: len as u64 / SECTOR as u64, num, disk };
    let lap = all.iter().any(|q| q.num != 0 && (op == BLKPG_ADD_PARTITION || q.num != num) && p.start < q.start + q.len && p.start + p.len > q.start);
    match (op, i) {
        (BLKPG_ADD_PARTITION, _) if num >= ptable::MAX => Err(crate::why::inval()),
        (BLKPG_ADD_PARTITION, None) if !lap => {
            let i = all.iter().position(|q| q.num > num).unwrap_or(all.len());
            all.insert(i, p);
            info.insert(i, Info::NONE);
            count_room(disk);
            add_node(&p);
            Ok(())
        }
        (BLKPG_ADD_PARTITION, _) => Err(-EBUSY),
        (BLKPG_RESIZE_PARTITION, None) => Err(-ENXIO),
        (BLKPG_RESIZE_PARTITION, Some(i)) => {
            if p.start != all[i].start {
                return Err(crate::why::inval());
            }
            if lap {
                return Err(-EBUSY);
            }
            all[i].len = p.len;
            Ok(())
        }
        _ => Err(crate::why::inval()),
    }
}

/// ディスクの形 (Linux の sd_getgeo と scsicam_bios_param): (heads, sectors, cylinders)。MBR のいちばん後ろの区画の
/// 終わりの CHS が LBA とあえばそれ (scsi_partsize)、でなければ 1024 シリンダ、トラックに 62 セクタまでの形 (setsize)、
/// それもだめなら 64 と 32 (大きければ 255 と 63)
pub fn disk_geo(disk: u8) -> Option<(u32, u32, u32)> {
    let g = gendisk(disk)?;
    let cap = g.parts.first()?.len;
    let mut mbr = [0u8; SECTOR];
    if (g.read)(g.key, 0, &mut mbr, true).is_ok() && mbr[510] == 0x55 && mbr[511] == 0xaa {
        let ent = |i: usize| &mbr[446 + i * 16..462 + i * 16];
        let cyl_of = |c: u8, s: u8| c as i64 + (((s & 0xc0) as i64) << 2);
        let mut best: Option<(i64, usize)> = None;
        for i in 0..4 {
            let e = ent(i);
            let cyl = cyl_of(e[3], e[2]);
            if e[4] != 0 && best.is_none_or(|(c, _)| cyl > c) {
                best = Some((cyl, i));
            }
        }
        if let Some((_, i)) = best {
            let e = ent(i);
            let (eh, es, ec) = (e[5] as i64, (e[6] & 0x3f) as i64, cyl_of(e[7], e[6]));
            if es != 0 {
                let physical = ec * (eh + 1) * es + eh * es + es;
                let logical = u32::from_le_bytes(e[8..12].try_into().unwrap()).wrapping_add(u32::from_le_bytes(e[12..16].try_into().unwrap())) as i64;
                let ext_cyl = (logical - (eh * es + es)) / (eh + 1) / es;
                let ext_physical = ext_cyl * (eh + 1) * es + eh * es + es;
                if logical == physical || (ec == 1023 && ext_physical == logical) {
                    return Some(((eh + 1) as u32, es as u32, (cap / ((eh + 1) * es) as u64) as u32));
                }
            }
        }
    }
    let (mut h, mut s, mut c) = (64u64, 32u64, cap >> 11);
    let mut bad = true;
    if cap < 1 << 32 {
        let (mut cy, mut se) = (1024u64, 62u64);
        let mut hd = cap / (cy * se);
        if cap % (cy * se) != 0 {
            hd += 1;
            se = cap / (cy * hd);
            if cap % (cy * hd) != 0 {
                se += 1;
                cy = cap / (hd * se);
            }
        }
        (h, s, c, bad) = (hd, se, cy, cy == 0);
    }
    if bad || h > 255 || s > 63 {
        (h, s) = if cap >> 11 > 65534 { (255, 63) } else { (64, 32) };
        c = if cap > 65535 * 63 * 255 { 65535 } else { cap / (h * s) };
    }
    Some((h as u32, s as u32, c as u32))
}

fn dev() -> Result<Dev, i64> {
    DEV.val().ok_or(-6)
}

fn raw_read(d: Dev, sector: u64, buf: &mut [u8]) -> Result<(), i64> {
    match d {
        Dev::Virtio => virtio_blk::read(0, sector, buf),
        Dev::Nvme => nvme::read(0, sector, buf),
        Dev::Sd => sd::read(sector, buf),
    }
}

/// 眠って待つ読み (virtio と NVMe。SD はいままでどおり回って待つ)
fn raw_read_wait(d: Dev, sector: u64, buf: &mut [u8]) -> Result<(), i64> {
    match d {
        Dev::Virtio => virtio_blk::read_wait(0, sector, buf),
        Dev::Nvme => nvme::read_wait(0, sector, buf),
        Dev::Sd => sd::read(sector, buf),
    }
}

/// 眠って待つ書き (virtio と NVMe。SD はいままでどおり回って待つ)
fn raw_write_wait(d: Dev, sector: u64, buf: &[u8]) -> Result<(), i64> {
    match d {
        Dev::Virtio => virtio_blk::write_wait(0, sector, buf),
        Dev::Nvme => nvme::write_wait(0, sector, buf),
        Dev::Sd => sd::write(sector, buf),
    }
}

fn raw_write(d: Dev, sector: u64, buf: &[u8]) -> Result<(), i64> {
    match d {
        Dev::Virtio => virtio_blk::write(0, sector, buf),
        Dev::Nvme => nvme::write(0, sector, buf),
        Dev::Sd => sd::write(sector, buf),
    }
}

/// 区画ごとの読み書きの数 (/proc/diskstats): [番号] = (読んだ回数, 読んだセクタ, 読んだ ms, 書いた回数, 書いたセクタ, 書いた ms,
/// 捨てた回数, 捨てたセクタ, 捨てた ms, flush の回数, flush の ms) (Linux の part_stat の ios、sectors、nsecs の STAT_READ、
/// STAT_WRITE、STAT_DISCARD、STAT_FLUSH)。番号 0 はディスク全体 (どの区画のものも足す。flush はディスク全体にだけ)
pub const MAX_PARTS: usize = 16;
pub const NSTAT: usize = 11;
/// 数の種類 (IO の列のはじめ: 回数、セクタ、ms。flush はセクタがなく、回数と ms)
const ST_READ: usize = 0;
const ST_WRITE: usize = 3;
const ST_DISCARD: usize = 6;
const ST_FLUSH: usize = 9;
// BKL を持たない読み書き (fsync を待つあいだなど) からも足すので atomic
static IO: [[AtomicU64; NSTAT]; MAX_PARTS] = [const { [const { AtomicU64::new(0) }; NSTAT] }; MAX_PARTS];

/// 装置がしくじった要求を知らせる (Linux の blk_print_req_error の行): op は Linux の REQ_OP_*、sector はディスクの番号。
/// 書けなかったものは、書けるまで持っていてまた書く (vfs::sync_error)。aios health がこの行を見る
#[cold]
fn failed(p: &Part, op: u32, sector: u64, e: i64) {
    static SAY: crate::kmsg::Ratelimit = crate::kmsg::Ratelimit::new();
    if e != -5 || !SAY.ok("blk_print_req_error") {
        return;
    }
    let what = match op {
        0 => "READ",
        1 => "WRITE",
        2 => "FLUSH",
        3 => "DISCARD",
        _ => "WRITE_ZEROES",
    };
    println!("I/O error, dev {}, sector {} op {:#x}:({})", part_name(&Part { num: 0, ..*p }).trim_start_matches("/dev/"), sector, op, what);
}

/// ディスクの sector (区画でなくディスクの番号) から sectors を読み書きした数。r はその答え
fn count(p: &Part, write: bool, sector: u64, sectors: u64, t0: u64, r: &Result<(), i64>) {
    if let Err(e) = r {
        failed(p, write as u32, sector, *e);
    }
    charge(p, write, sector, sectors, 1);
    stat_add(p, if write { ST_WRITE } else { ST_READ }, 1, sectors, t0);
}

/// cgroup の io の、ディスクの番号 (blkcg.rs): root のあるディスクがいつも 0 (Part の disk の番号と、0 番を入れかえる。2 度でもとに)
fn io_number(disk: u8) -> u8 {
    match root().disk {
        r if disk == r => 0,
        r if disk == 0 => r,
        _ => disk,
    }
}

/// 区画 p のファイルに書いたものを数えるディスク (loop の上のものは、もとのファイルのあるディスク。どれでもなければ NO_DISK)
pub fn io_disk(p: &Part) -> u8 {
    gendisk(p.disk).and_then(|g| g.hidden).unwrap_or(io_number(p.disk))
}

/// ブロック装置 (か、それに載っているファイルシステム) の番号から、io_disk
fn io_disk_of(dev: (u32, u32)) -> u8 {
    let under = DISKS.get().iter().flatten().find_map(|g| g.hidden.filter(|_| (g.major, g.first_minor) == dev));
    under.or_else(|| part_of_dev(dev.0, dev.1).map(|p| io_disk(&p))).unwrap_or(crate::blkcg::NO_DISK)
}

/// cgroup の io で見えるディスク: 番号と (major, minor) (区画でなくディスクそのもの)。root のあるものから
pub fn io_disks() -> alloc::vec::Vec<(u8, (u32, u32))> {
    let first = DEV.val().map(|d| (0, (major(d), 0)));
    let all = first.into_iter().chain(gendisks().map(|(k, g)| (k, (g.major, g.first_minor))));
    let mut v: alloc::vec::Vec<_> = all.map(|(k, dev)| (io_number(k), dev)).collect();
    v.sort_unstable();
    v
}

/// cgroup の io.stat と io.max に (読み書きしたタスクの入れものに。1 つの要求で 1 回)。loop の上のものは、もとのファイルの読み書きのところで
fn charge(p: &Part, write: bool, sector: u64, sectors: u64, ios: u64) {
    if p.disk == root().disk || !on_file(p) {
        crate::blkcg::account(io_number(p.disk), write, sector, sectors * SECTOR as u64, ios);
    }
}

/// 区画 p (とディスク全体) に、種類 op (ST_*) を ios 回、sectors セクタ、t0 から今までの ms 足す (Linux の
/// blk_account_io_done の part_stat_add。flush は blk_account_io_flush と同じくディスク全体にだけ、セクタなし)。
/// queue/iostats が 0 なら数えない (Linux の blk_queue_io_stat)
fn stat_add(p: &Part, op: usize, ios: u64, sectors: u64, t0: u64) {
    let ms = (crate::timer::uptime_ns() - t0) / 1_000_000;
    let mut d = [0u64; NSTAT];
    d[op] = ios;
    if op == ST_FLUSH {
        d[op + 1] = ms;
    } else {
        (d[op + 1], d[op + 2]) = (sectors, ms);
    }
    let nums = [0, p.num];
    let nums = &nums[..if p.num == 0 || op == ST_FLUSH { 1 } else { 2 }];
    if let Some(g) = gendisk(p.disk) {
        if crate::blkqueue::no_stats(g.seq) {
            return;
        }
        for &n in nums {
            if let Some(c) = g.io.get_mut(n) {
                c.iter_mut().zip(d).for_each(|(c, d)| *c += d);
            }
        }
        return;
    }
    if crate::blkqueue::no_stats(1) {
        return;
    }
    for &n in nums {
        if let Some(c) = IO.get(n) {
            for (c, d) in c.iter().zip(d).filter(|(_, d)| *d != 0) {
                c.fetch_add(d, Ordering::Relaxed);
            }
        }
    }
}

/// ドライバが ios こ のコマンドで、ディスクの sector から sectors を捨てた (zero なら 0 にした) 数: 0 にするのは書いた数に
/// (Linux の op_stat_group: REQ_OP_WRITE_ZEROES は STAT_WRITE)。cgroup の io.stat にも (Linux の blk_cgroup_bio_start: 捨てる
/// のは dbytes と dios、0 にするのは wbytes と wios)
fn count_hw(p: &Part, zero: bool, sector: u64, sectors: u64, ios: u64, t0: u64) {
    if ios == 0 {
        return;
    }
    if zero {
        charge(p, true, sector, sectors, ios);
    } else if !on_file(p) {
        crate::blkcg::account_discard(io_number(p.disk), sectors * SECTOR as u64, ios);
    }
    stat_add(p, if zero { ST_WRITE } else { ST_DISCARD }, ios, sectors, t0);
}

/// 区画の読み書きの数 (足したディスクのものも)
pub fn part_io(p: &Part) -> [u64; NSTAT] {
    match gendisk(p.disk) {
        Some(g) => g.io.get(p.num).copied().unwrap_or([0; NSTAT]),
        None => io_stats(p.num),
    }
}

/// 区画 (番号) の読み書きの数
pub fn io_stats(num: usize) -> [u64; NSTAT] {
    IO.get(num).map(|c| core::array::from_fn(|i| c[i].load(Ordering::Relaxed))).unwrap_or([0; NSTAT])
}

/// /sys/block/*/stat と区画の stat の 17 列 (Linux の part_stat_show: 読んだ回数 まとめた数 セクタ ms、書いた回数 まとめた数
/// セクタ ms、動いている数 ms 重みつき ms、捨てた回数 まとめた数 セクタ ms、flush の回数 ms)。aios はまとめず、動いている
/// ms と重みつき ms は 4 つの ms の和 (/proc/diskstats と同じ)
pub fn stat_text(c: &[u64; NSTAT]) -> String {
    let busy = c[2] + c[5] + c[8] + c[10];
    let v = [c[0], 0, c[1], c[2], c[3], 0, c[4], c[5], 0, busy, busy, c[6], 0, c[7], c[8], c[9], c[10]];
    let mut s: String = v.iter().map(|x| format!("{:8} ", x)).collect();
    s.pop();
    s.push('\n');
    s
}

/// 足したディスクの区画の読み書き (範囲は見てある)
fn gd_read(p: &Part, sector: u64, buf: &mut [u8], sleep: bool) -> Result<(), i64> {
    let g = gendisk(p.disk).filter(|g| !g.dead).ok_or(-5)?;
    let t0 = crate::timer::uptime_ns();
    let r = (g.read)(g.key, p.start + sector, buf, sleep);
    count(p, false, p.start + sector, (buf.len() / SECTOR) as u64, t0, &r);
    r
}

fn gd_write(p: &Part, sector: u64, buf: &[u8], sleep: bool) -> Result<(), i64> {
    let g = gendisk(p.disk).filter(|g| !g.dead).ok_or(-5)?;
    if read_only(p) {
        return Err(-30);
    }
    let t0 = crate::timer::uptime_ns();
    let r = (g.write)(g.key, p.start + sector, buf, sleep);
    count(p, true, p.start + sector, (buf.len() / SECTOR) as u64, t0, &r);
    r
}

// ---- 書いてよいディスク ----
// aios.disks=root なら、書くのは root のあるディスクだけ: ほかのディスクは書けないものにし (BLKROGET が 1、書けば EROFS)、
// NVMe は root= が名前で指すか、rd.modules_load=nvme と言わなければ起こしもしない。aios.disks=all なら Linux と同じにみな書ける。言わなければ CPU の
// 種類のもの (arch の ONLY_ROOT_DISK): x86_64 の PC には、ほかの OS のディスクがある。動かしてからは BLKROSET
// (blockdev --setrw) で、ディスクごとに書けるようにできる (CAP_SYS_ADMIN)

/// みなに書いてよいか (aios.disks)
fn write_all() -> bool {
    match crate::dtb::arg("aios.disks") {
        Some("all") => true,
        Some("root") => false,
        _ => !crate::arch::abi::ONLY_ROOT_DISK,
    }
}

/// はじめのディスク (disk 0) の書けなくした区画 (Gendisk の ro_set と同じ)
static RO0: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// 書けないか (Linux の bdev_read_only: ディスクが書けないか、ディスク全体か区画を書けなくした)
pub fn read_only(p: &Part) -> bool {
    let (hw, set) = match gendisk(p.disk) {
        Some(g) => (g.ro, g.ro_set),
        None => (false, RO0.load(Ordering::Relaxed)),
    };
    hw || set & (1 | 1 << p.num.min(31)) != 0
}

/// 書けなくする・書けるようにする (Linux の bdev_set_flag(BD_READ_ONLY))
fn set_read_only(p: &Part, on: bool) {
    let bit = 1 << p.num.min(31);
    let set = |v: u32| if on { v | bit } else { v & !bit };
    // NVMe はドライバも自分で見る
    match gendisk(p.disk) {
        Some(g) => {
            g.ro_set = set(g.ro_set);
            if g.major == NVME_MAJOR {
                nvme::set_writable(g.key, g.ro_set & 1 == 0);
            }
        }
        None => {
            RO0.store(set(RO0.load(Ordering::Relaxed)), Ordering::Relaxed);
            if DEV.val() == Some(Dev::Nvme) {
                nvme::set_writable(0, RO0.load(Ordering::Relaxed) & 1 == 0);
            }
        }
    }
}

/// 眠らない (大きなロックを放さない) 読み書き: とちゅうでほかの人に見せられないもののため (swap.rs)
pub fn read_now(p: &Part, sector: u64, buf: &mut [u8]) -> Result<(), i64> {
    if p.disk != 0 {
        return if sector + (buf.len() / SECTOR) as u64 > p.len { Err(-5) } else { gd_read(p, sector, buf, false) };
    }
    part_read(p, sector, buf, false)
}

pub fn write_now(p: &Part, sector: u64, buf: &[u8]) -> Result<(), i64> {
    if p.disk != 0 {
        return if sector + (buf.len() / SECTOR) as u64 > p.len || crate::debug::should_fail_io() { Err(-5) } else { gd_write(p, sector, buf, false) };
    }
    part_write(p, sector, buf, false)
}

/// 眠って待つ読み
pub fn read_sleep(p: &Part, sector: u64, buf: &mut [u8]) -> Result<(), i64> {
    part_read(p, sector, buf, true)
}

/// 区画 p の中の sector から読む。virtio、NVMe、SD は回って待つ (呼ぶ人が、眠れないところかもしれない)。足したディスク (USB、
/// SATA) は、いつも眠って待つ (大きなロックを放す)。それでは困るなら read_now
pub fn read_part(p: &Part, sector: u64, buf: &mut [u8]) -> Result<(), i64> {
    part_read(p, sector, buf, false)
}

pub fn write_part(p: &Part, sector: u64, buf: &[u8]) -> Result<(), i64> {
    part_write(p, sector, buf, false)
}

fn part_read(p: &Part, sector: u64, buf: &mut [u8], sleep: bool) -> Result<(), i64> {
    let _p = crate::prof::span("block:read");
    if sector + (buf.len() / SECTOR) as u64 > p.len {
        return Err(-5);
    }
    if p.disk != 0 {
        return gd_read(p, sector, buf, true);
    }
    let t0 = crate::timer::uptime_ns();
    crate::trace::blk(false, p.start + sector, (buf.len() / SECTOR) as u64);
    let r = if sleep { raw_read_wait(dev()?, p.start + sector, buf) } else { raw_read(dev()?, p.start + sector, buf) };
    crate::trace::blk_done(t0);
    count(p, false, p.start + sector, (buf.len() / SECTOR) as u64, t0, &r);
    r
}

fn part_write(p: &Part, sector: u64, buf: &[u8], sleep: bool) -> Result<(), i64> {
    let _p = crate::prof::span("block:write");
    if sector + (buf.len() / SECTOR) as u64 > p.len || crate::debug::should_fail_io() {
        return Err(-5);
    }
    if p.disk != 0 {
        return gd_write(p, sector, buf, true);
    }
    if read_only(p) {
        return Err(-30);
    }
    let t0 = crate::timer::uptime_ns();
    crate::trace::blk(true, p.start + sector, (buf.len() / SECTOR) as u64);
    let r = if sleep { raw_write_wait(dev()?, p.start + sector, buf) } else { raw_write(dev()?, p.start + sector, buf) };
    crate::trace::blk_done(t0);
    count(p, true, p.start + sector, (buf.len() / SECTOR) as u64, t0, &r);
    r
}

/// /proc/partitions (Linux の block/genhd.c の show_partition: major minor #blocks (1 KiB) 名前。大きさのわからない
/// ものは出さない。まだ: つないだ loop)
pub fn proc_partitions() -> String {
    let mut s = String::from("major minor  #blocks  name\n\n");
    let added = gendisks().flat_map(|(_, g)| g.parts.clone());
    for p in parts().into_iter().filter(|p| p.len != 0 && p.len != u64::MAX).chain(added) {
        let (ma, mi) = dev_of_part(&p);
        s += &format!("{:4}  {:7} {:10} {}\n", ma, mi, p.len / 2, part_name(&p).trim_start_matches("/dev/"));
    }
    s
}

/// /proc/diskstats (Linux の diskstats_show と同じ 20 列: major minor 名前、読んだ回数 まとめた数 セクタ ms、書いた回数
/// まとめた数 セクタ ms、動いている数 ms 重みつき ms、捨てた回数 まとめた数 セクタ ms、flush の回数 ms)。aios は
/// まとめず、動いている ms と重みつき ms は 4 つの ms の和
pub fn proc_diskstats() -> String {
    let mut s = String::new();
    let added = gendisks().flat_map(|(_, g)| g.parts.clone());
    for p in parts().into_iter().chain(added) {
        let (ma, mi) = dev_of_part(&p);
        let c = part_io(&p);
        let busy = c[2] + c[5] + c[8] + c[10];
        s += &format!(
            "{:4} {:7} {} {} 0 {} {} {} 0 {} {} 0 {} {} {} 0 {} {} {} {}\n",
            ma,
            mi,
            part_name(&p).trim_start_matches("/dev/"),
            c[0],
            c[1],
            c[2],
            c[3],
            c[4],
            c[5],
            busy,
            busy,
            c[6],
            c[7],
            c[8],
            c[9],
            c[10]
        );
    }
    s
}

/// 回るディスクか (/sys/block/*/queue/rotational と cgroup の iocost の既定: Linux の virtio-blk は回るもの
/// (BLK_FEAT_ROTATIONAL)、USB の sd も回るもの (sd_read_block_characteristics で知らされなければ)、NVMe と SD (mmc) は
/// 回らない)
pub fn rotational() -> bool {
    crate::blkqueue::rotational(crate::blkqueue::key(root().disk)).unwrap_or_else(|| queue_hw(root().disk).rotational)
}

/// ディスク disk の要求の時間切れ (ms: queue/io_timeout と、sd の device/timeout)
pub fn timeout_ms(disk: u8) -> u32 {
    crate::blkqueue::timeout_ms(crate::blkqueue::key(disk), &queue_hw(disk))
}

/// queue/ に見せるドライバの決めるもの (Linux の queue_limits のハードウェアのものと tag_set): virtio-blk は回るもので
/// 1 つの要求の上限なし (UINT_MAX)、NVMe は MDTS と PRP の表 1 ページまで、SD は回らない。足したディスク (USB の sd) は
/// そのドライバが Gendisk に
pub fn queue_hw(disk: u8) -> crate::blkqueue::Hw {
    if let Some(g) = gendisk(disk) {
        return crate::blkqueue::Hw { wc: g.wce, ..g.hw };
    }
    drv_hw(dev().ok(), 0, &hw_limits(&root_disk()))
}

/// ドライバ d の k 番目のディスク (形は l) の、queue/ に見せるもの
fn drv_hw(d: Option<Dev>, k: usize, l: &Limits) -> crate::blkqueue::Hw {
    let wc = match d {
        Some(Dev::Virtio) => virtio_blk::writeback(k) == Some(true),
        Some(Dev::Nvme) => nvme::ident(k).is_some_and(|i| i.vwc),
        _ => false,
    };
    crate::blkqueue::Hw {
        rotational: d == Some(Dev::Virtio),
        add_random: false,
        wc,
        fua: d == Some(Dev::Nvme) && wc,
        max_hw_sectors: match d {
            Some(Dev::Nvme) => (nvme::max_pages(k) * crate::memlayout::PGSIZE / SECTOR) as u32,
            // SDHCI の BLKSIZECNT のブロックの数 (16 ビット)
            Some(Dev::Sd) => 0xffff,
            _ => u32::MAX,
        },
        logical: l.logical,
        physical: l.physical,
        io_min: l.io_min,
        io_opt: l.io_opt,
        discard_gran: l.discard_gran,
        discard_max: l.discard_max,
        wzeroes_unmap: l.zeroes_unmap,
        depth: l.depth,
        // Linux の NVME_IO_TIMEOUT と、mmc の blk_queue_rq_timeout (60 秒)
        timeout_ms: match d {
            Some(Dev::Nvme) => Some(30000),
            Some(Dev::Sd) => Some(60000),
            _ => None,
        },
    }
}

/// root のあるディスクの番号 (cgroup の io.cost と io.latency の "MAJ:MIN"。区画でなくディスクそのもの)
pub fn disk_dev() -> Option<(u32, u32)> {
    if let Some(g) = gendisk(root().disk) {
        return Some((g.major, g.first_minor));
    }
    Some((major(DEV.val()?), 0))
}

/// cgroup の根の io.stat (Linux の blkcg_print_stat と blkcg_fill_root_iostats: ディスクごとに "MAJ:MIN" と、読み書きが
/// あればディスク全体の数。捨てたものも)。root のあるディスクから
pub fn cgroup_io_stat() -> String {
    let mut s = String::new();
    for (k, (ma, mi)) in io_disks() {
        let c = part_io(&Part { num: 0, disk: io_number(k), ..root() });
        s += &format!("{}:{} ", ma, mi);
        if c[0] + c[3] > 0 {
            let b = SECTOR as u64;
            s += &format!("rbytes={} wbytes={} rios={} wios={} dbytes={} dios={}", c[1] * b, c[4] * b, c[0], c[3], c[7] * b, c[6]);
        }
        s.push('\n');
    }
    s
}

/// 区画 p から、回って待って読む (extfs)。読んだバイトは読ませたスレッドの /proc/PID/io の read_bytes に (Linux の submit_bio)
pub fn read(p: &Part, sector: u64, buf: &mut [u8]) -> Result<(), i64> {
    crate::proc::io_add(crate::proc::IO_READ_BYTES, buf.len() as u64);
    if p.disk != 0 && sector + (buf.len() / SECTOR) as u64 <= p.len {
        let _p = crate::prof::span("block:read");
        return gd_read(p, sector, buf, false);
    }
    read_part(p, sector, buf)
}

/// 区画 p から、眠って待って読む (extfs の読むだけの道。大きなロックはほかの CPU が使う)
pub fn read_wait(p: &Part, sector: u64, buf: &mut [u8]) -> Result<(), i64> {
    let _p = crate::prof::span("block:read");
    crate::proc::io_add(crate::proc::IO_READ_BYTES, buf.len() as u64);
    if sector + (buf.len() / SECTOR) as u64 > p.len {
        return Err(-5);
    }
    if p.disk != 0 {
        return gd_read(p, sector, buf, true);
    }
    let t0 = crate::timer::uptime_ns();
    crate::trace::blk(false, p.start + sector, (buf.len() / SECTOR) as u64);
    let r = raw_read_wait(dev()?, p.start + sector, buf);
    crate::trace::blk_done(t0);
    count(p, false, p.start + sector, (buf.len() / SECTOR) as u64, t0, &r);
    r
}

/// 区画 p へ、回って待って書く (extfs)
pub fn write(p: &Part, sector: u64, buf: &[u8]) -> Result<(), i64> {
    if p.disk != 0 && sector + (buf.len() / SECTOR) as u64 <= p.len {
        let _p = crate::prof::span("block:write");
        if crate::debug::should_fail_io() {
            return Err(-5);
        }
        return gd_write(p, sector, buf, false);
    }
    write_part(p, sector, buf)
}

/// 区画 p の sector から、pages (each バイトずつ) へつづけて読む (extfs の先読み: キャッシュのページそのものへ)
pub fn read_pages(p: &Part, sector: u64, pages: &[*mut u8], each: usize, sleep: bool) -> Result<(), i64> {
    let _p = crate::prof::span("block:read");
    crate::proc::io_add(crate::proc::IO_READ_BYTES, (pages.len() * each) as u64);
    rw_pages(p, sector, pages, each, false, sleep)
}

/// 区画 p の sector から、pages (each バイトずつ) をつづけて、眠って待って書く (extfs の眠って書く書き出しの、ファイルの中身:
/// キャッシュのページそのものから。スワップも)
pub fn write_pages_wait(p: &Part, sector: u64, pages: &[*mut u8], each: usize) -> Result<(), i64> {
    let _p = crate::prof::span("block:write");
    if crate::debug::should_fail_io() {
        return Err(-5);
    }
    if read_only(p) {
        return Err(-30);
    }
    rw_pages(p, sector, pages, each, true, true)
}

/// 区画 p の sector から、pages をつづけて読み書きする。virtio と NVMe は写さずに 1 つの要求で (入るだけずつ)、SD は 1 つの
/// バッファに写して
fn rw_pages(p: &Part, sector: u64, pages: &[*mut u8], each: usize, write: bool, sleep: bool) -> Result<(), i64> {
    let all = (pages.len() * each / SECTOR) as u64;
    if sector + all > p.len {
        return Err(-5);
    }
    if let Some(g) = gendisk(p.disk) {
        if g.dead {
            return Err(-5);
        }
        let t0 = crate::timer::uptime_ns();
        let r = (g.pages)(g.key, p.start + sector, pages, each, write, sleep);
        count(p, write, p.start + sector, all, t0, &r);
        return r;
    }
    // (外して、もうないディスク: はじめのディスクのほうへ行かない)
    if p.disk != 0 {
        return Err(-5);
    }
    let d = dev()?;
    // 写さずに渡せるのは virtio でかたまりを 2 つ以上入れられるときと NVMe (ページごとの PRP)。ほかは 1 つのバッファに写して
    let direct = (d == Dev::Virtio && virtio_blk::max_segs(0) > 1) || d == Dev::Nvme;
    let per = match d {
        Dev::Virtio if direct => virtio_blk::max_segs(0),
        // 1 つのコマンドのページの数 (each がページより小さければ、そのぶん多く)
        Dev::Nvme => (nvme::max_pages(0) * crate::memlayout::PGSIZE / each.max(1)).max(1),
        _ => pages.len().max(1),
    };
    let spp = (each / SECTOR) as u64;
    let mut at = sector;
    for chunk in pages.chunks(per) {
        let n = chunk.len() as u64 * spp;
        let t0 = crate::timer::uptime_ns();
        crate::trace::blk(write, p.start + at, n);
        let r = match d {
            Dev::Nvme => nvme::rw_pages(0, p.start + at, chunk, each, write, sleep),
            Dev::Virtio if direct => virtio_blk::rw_pages(0, p.start + at, chunk, each, write, sleep),
            _ => bounced(d, p.start + at, chunk, each, write, sleep),
        };
        crate::trace::blk_done(t0);
        count(p, write, p.start + at, n, t0, &r);
        r?;
        at += n;
    }
    Ok(())
}

/// rw_pages の、1 つのバッファに写してするもの (とれなければ、ページごとに)
fn bounced(d: Dev, sector: u64, pages: &[*mut u8], each: usize, write: bool, sleep: bool) -> Result<(), i64> {
    // SAFETY: pages はみな、呼ぶ人の each バイト
    let part = |p: *mut u8| unsafe { core::slice::from_raw_parts_mut(p, each) };
    let io = |at: u64, b: &mut [u8]| match (write, sleep) {
        (true, true) => raw_write_wait(d, at, b),
        (true, false) => raw_write(d, at, b),
        (false, true) => raw_read_wait(d, at, b),
        (false, false) => raw_read(d, at, b),
    };
    let Ok(mut buf) = crate::heap::try_vec(pages.len() * each, false) else {
        return pages.iter().zip(0..).try_for_each(|(&p, i)| io(sector + i * (each / SECTOR) as u64, part(p)));
    };
    if write {
        buf.chunks_mut(each).zip(pages).for_each(|(b, &p)| b.copy_from_slice(part(p)));
        return io(sector, &mut buf);
    }
    io(sector, &mut buf)?;
    buf.chunks(each).zip(pages).for_each(|(b, &p)| part(p).copy_from_slice(b));
    Ok(())
}

/// 区画 p へ、眠って待って書く (extfs の眠って書く書き出し。大きなロックはほかの CPU が使う)
pub fn write_wait(p: &Part, sector: u64, buf: &[u8]) -> Result<(), i64> {
    let _p = crate::prof::span("block:write");
    if sector + (buf.len() / SECTOR) as u64 > p.len || crate::debug::should_fail_io() {
        return Err(-5);
    }
    if p.disk != 0 {
        return gd_write(p, sector, buf, true);
    }
    if read_only(p) {
        return Err(-30);
    }
    let t0 = crate::timer::uptime_ns();
    crate::trace::blk(true, p.start + sector, (buf.len() / SECTOR) as u64);
    let r = raw_write_wait(dev()?, p.start + sector, buf);
    crate::trace::blk_done(t0);
    count(p, true, p.start + sector, (buf.len() / SECTOR) as u64, t0, &r);
    r
}

/// 区画 p ののっているディスクの書きこみのキャッシュをディスクへ (extfs と、ディスクの fsync: Linux の blkdev_issue_flush)。
/// キャッシュのないもの (SD) と、前の flush から書いていないものは何もしない。sleep なら眠って待つ。数えかたも Linux と同じ: キャッシュがあれば区画とディスク全体の書いた回数に 1 (セクタのない
/// REQ_PREFLUSH の書きこみ)、flush のコマンドを出したらディスク全体の flush に 1 (blk_account_io_flush)
pub fn flush(p: &Part, sleep: bool) -> Result<(), i64> {
    // queue/write_cache を write through にしたら flush しない (Linux は REQ_PREFLUSH を落とす)
    if crate::blkqueue::wc_off(crate::blkqueue::key(p.disk)) {
        return Ok(());
    }
    let t0 = crate::timer::uptime_ns();
    let issued = if let Some(g) = gendisk(p.disk) {
        let _p = crate::prof::span("block:flush");
        // 書きの消えた root は、起こしなおすまで flush できない: 1 度だけしくじると、次のコミットが、消えた書きのあるままジャーナルの
        // 頭を進めてしまう
        if g.dead || g.lost > 0 && p.disk == root().disk {
            return Err(-5);
        }
        (g.flush)(g.key, sleep).inspect_err(|&e| failed(p, 2, 0, e))?;
        g.wce
    } else if p.disk != 0 {
        return Err(-5);
    } else {
        let Ok(d) = dev() else { return Ok(()) };
        let _p = crate::prof::span("block:flush");
        match d {
            Dev::Virtio => virtio_blk::flush(0, sleep),
            Dev::Nvme => nvme::flush(0, sleep),
            Dev::Sd => Ok(false),
        }
        .inspect_err(|&e| failed(p, 2, 0, e))?
    };
    if write_cache(p.disk) {
        // cgroup の io.stat の wios にも (Linux の blk_cgroup_bio_start: 中身のない書きこみの bio)
        charge(p, true, 0, 0, 1);
        stat_add(p, ST_WRITE, 1, 0, t0);
    }
    if issued {
        stat_add(p, ST_FLUSH, 1, 0, t0);
    }
    Ok(())
}

/// 区画 p ののっているディスクの形 (足したディスク (sd、loop) は 512 バイトのブロックだけ)
pub fn limits(p: &Part) -> Limits {
    let mut l = hw_limits(p);
    // queue/discard_max_bytes で変えた捨てる上限 (と、0 にしたら捨てるかたまりも 0)
    let key = crate::blkqueue::key(p.disk);
    if let Some((max, gran)) = crate::blkqueue::discard(key, &queue_hw(p.disk)) {
        (l.discard_max, l.discard_gran) = (max, gran);
    }
    l
}

/// ディスクのちぎれずに書ける大きさ (Linux の blk_validate_atomic_write_limits と blk_atomic_writes_update_limits):
/// ドライバの言う大きさが 2 のべきでないなどおかしければ、できない。1 つの要求に入ると約束できる大きさ
/// (max_hw_sectors と、はじめとおわりのかたまりは論理ブロック、ほかはページのかたまり (256 まで) の 2 のべき) まで
pub fn atomic(disk: u8) -> Option<Atomic> {
    let l = hw_limits(&Part { start: 0, len: 0, num: 0, disk });
    let a = l.atomic?;
    let ok = a.max != 0
        && a.unit_min.is_power_of_two()
        && a.unit_max.is_power_of_two()
        && a.unit_min <= a.unit_max
        && a.unit_max <= a.max
        && (a.boundary == 0 || (a.max <= a.boundary && (a.boundary / SECTOR as u32).is_power_of_two()));
    if !ok {
        return None;
    }
    let max_hw = queue_hw(disk).max_hw_sectors as u64 / (l.logical as u64 / SECTOR as u64).max(1) * (l.logical as u64 / SECTOR as u64).max(1);
    // blk_queue_max_guaranteed_bio
    let segs = l.segments.min(256) as u64;
    let bio = segs.min(2) * l.logical as u64 + segs.saturating_sub(2) * crate::memlayout::PGSIZE as u64;
    let limit = (max_hw * SECTOR as u64).min(bio);
    if limit == 0 {
        return None;
    }
    let limit = 1u64 << limit.ilog2();
    Some(Atomic {
        max: ((a.max as u64 / SECTOR as u64).min(max_hw) * SECTOR as u64) as u32,
        unit_min: (a.unit_min as u64).min(limit) as u32,
        unit_max: (a.unit_max as u64).min(limit) as u32,
        boundary: a.boundary / SECTOR as u32 * SECTOR as u32,
        align: a.unit_min.max(a.boundary),
    })
}

/// 区画 p でちぎれずに書ける大きさ (Linux の bdev_can_atomic_write: ディスクにあって、区画はそろって始まるもの)
pub fn part_atomic(p: &Part) -> Option<Atomic> {
    let a = atomic(p.disk)?;
    if a.unit_min == 0 || (p.num != 0 && p.start % (a.align as u64 / SECTOR as u64).max(1) != 0) {
        return None;
    }
    Some(a)
}

/// ちぎれずに書く (Linux の blkdev_write_iter の RWF_ATOMIC: 書けるように開いた区画 p の pos へ src)。しくじりは
/// Linux と同じ順: 読むだけ (EPERM)、終わりから先 (ENOSPC)、O_DIRECT でない RWF_NOWAIT (EOPNOTSUPP)、入れ物が
/// 1 つでない・長さが 2 のべきでない・位置が長さにそろわない (EINVAL)、O_DIRECT でない (EOPNOTSUPP)、終わりを
/// こえる (EINVAL)、論理ブロックにそろわない・メモリが dma_alignment にそろわない (EINVAL)、unit_max をこえる・
/// unit_min の倍でない・境をまたぐ (EINVAL)。たしかめてから、中身を fill で (入れ物 addr から: さわれなければ
/// EFAULT) 4 バイトにそろったバッファに写し、1 つのコマンドで書く
#[allow(clippy::too_many_arguments)]
fn atomic_write(
    p: &Part,
    pos: u64,
    segs: usize,
    addr: usize,
    len: usize,
    direct: bool,
    nowait: bool,
    fill: &mut dyn FnMut(&mut [u8]) -> Result<(), i64>,
) -> Result<usize, i64> {
    const EPERM: i64 = 1;
    const ENOSPC: i64 = 28;
    const EOPNOTSUPP: i64 = 95;
    let einval = crate::why::inval;
    if read_only(p) {
        return Err(-EPERM);
    }
    let size = p.len * SECTOR as u64;
    let n = len;
    let len = len as u64;
    if pos >= size {
        return Err(-ENOSPC);
    }
    if nowait && !direct {
        return Err(-EOPNOTSUPP);
    }
    if segs != 1 || !len.is_power_of_two() || pos % len != 0 {
        return Err(einval());
    }
    if !direct {
        return Err(-EOPNOTSUPP);
    }
    let l = limits(p);
    if len > size - pos || (pos | len) & (l.logical as u64 - 1) != 0 || addr as u64 & l.dma_align as u64 != 0 {
        return Err(einval());
    }
    let Some(a) = part_atomic(p) else { return Err(-EOPNOTSUPP) };
    let start = p.start * SECTOR as u64 + pos;
    if len > a.unit_max as u64 || len % a.unit_min as u64 != 0 {
        return Err(einval());
    }
    // nvme_valid_atomic_write: 境をまたげない
    if a.boundary != 0 && (len > a.boundary as u64 || start / a.boundary as u64 != (start + len - 1) / a.boundary as u64) {
        return Err(einval());
    }
    let mut words = crate::heap::try_vec_u64(n.div_ceil(8))?;
    let buf = &mut unsafe { core::slice::from_raw_parts_mut(words.as_mut_ptr() as *mut u8, words.len() * 8) }[..n];
    fill(buf)?;
    let _p = crate::prof::span("block:write");
    let sector = pos / SECTOR as u64;
    let t0 = crate::timer::uptime_ns();
    crate::trace::blk(true, p.start + sector, len / SECTOR as u64);
    let r = match dev() {
        Ok(Dev::Nvme) if p.disk == 0 => nvme::write_atomic(0, p.start + sector, buf),
        _ => Err(-EOPNOTSUPP),
    };
    crate::trace::blk_done(t0);
    count(p, true, p.start + sector, len / SECTOR as u64, t0, &r);
    r.map(|_| n)
}

/// 区画 p の sector へ、buf (ext4 のブロック 1 つ: extfs がたしかめた大きさとそろえ) をちぎれずに 1 つのコマンドで
/// 書く (Linux の ext4 の DIO の REQ_ATOMIC の bio)。ちぎれずに書けない区画は EOPNOTSUPP
pub fn write_atomic(p: &Part, sector: u64, buf: &[u8]) -> Result<(), i64> {
    let n = (buf.len() / SECTOR) as u64;
    if sector + n > p.len || crate::debug::should_fail_io() {
        return Err(-5);
    }
    if read_only(p) {
        return Err(-30);
    }
    if part_atomic(p).is_none() {
        return Err(-95);
    }
    // 書いた人の write_bytes は、extfs がブロックのキャッシュに入れたときに数えている
    let _p = crate::prof::span("block:write");
    let t0 = crate::timer::uptime_ns();
    crate::trace::blk(true, p.start + sector, n);
    let r = match dev() {
        Ok(Dev::Nvme) if p.disk == 0 => nvme::write_atomic(0, p.start + sector, buf),
        _ => Err(-95),
    };
    crate::trace::blk_done(t0);
    count(p, true, p.start + sector, n, t0, &r);
    r
}

/// ドライバの言うままのディスクの形
fn hw_limits(p: &Part) -> Limits {
    match dev() {
        _ if p.disk != 0 => gendisk(p.disk).map(|g| Limits {
            physical: g.hw.physical,
            io_min: g.hw.io_min,
            io_opt: g.hw.io_opt,
            depth: g.hw.depth,
            discard_gran: g.hw.discard_gran,
            discard_max: g.hw.discard_max,
            discard_segs: (g.hw.discard_max != 0) as u32,
            ..Limits::of(g.hw.logical)
        }),
        Ok(Dev::Virtio) => virtio_blk::limits(0),
        Ok(Dev::Nvme) => nvme::limits(0),
        // Linux の mmc の MMC_QUEUE_DEPTH
        Ok(Dev::Sd) => Some(Limits { depth: 64, ..Limits::of(SECTOR as u32) }),
        _ => None,
    }
    .unwrap_or(Limits::of(SECTOR as u32))
}

/// 区画の alignment_offset (Linux の bdev_alignment_offset: ディスク全体は形のまま、区画は始まりから
/// queue_limit_alignment_offset)
pub fn alignment_offset(p: &Part) -> u32 {
    let l = limits(p);
    if p.num == 0 {
        return l.align;
    }
    let g = l.physical.max(l.io_min) as u64;
    ((g + l.align as u64 - p.start * SECTOR as u64 % g) % g) as u32
}

/// 区画の discard_alignment (Linux の bdev_discard_alignment: ディスク全体と捨てられないディスクは 0、区画は始まりの
/// discard_granularity の中の位置から queue_limit_discard_alignment)
pub fn discard_alignment(p: &Part) -> u32 {
    let l = limits(p);
    if p.num == 0 || l.discard_max == 0 {
        return 0;
    }
    let g = (l.discard_gran as u64 / SECTOR as u64).max(1);
    ((g - p.start % g) % g * SECTOR as u64) as u32
}

/// ディスクの形 (HDIO_GETGEO: heads、sectors、cylinders)。virtio-blk は GEOMETRY かなければ 64 と 32 (Linux の
/// virtblk_getgeo)、NVMe も 64 と 32 (nvme_getgeo)、SD は 4 と 16 (mmc_blk_getgeo)。足したディスクは disk_geo
fn getgeo(p: &Part) -> (u32, u32, u32) {
    if p.disk != 0 {
        return disk_geo(p.disk).unwrap_or((64, 32, 0));
    }
    let cap = PARTS.get().first().map_or(0, |d| d.len);
    match (dev(), limits(p).geometry) {
        (Ok(Dev::Virtio), Some((c, h, s))) => (h as u32, s as u32, c as u32),
        (Ok(Dev::Sd), _) => (4, 16, (cap / 64) as u32),
        _ => (64, 32, (cap >> 11) as u32),
    }
}

/// ファイルの上のもの (loop) か: ページを空けるための書きこみが、またページを取るので、スワップにはしない
pub fn on_file(p: &Part) -> bool {
    p.disk != 0 && gendisk(p.disk).is_some_and(|g| g.hidden.is_some())
}

/// 区画をだれかがひとりじめしているか (Linux の bd_holder: 根のファイルシステム、マウント、O_EXCL で開いたもの、スワップ)
fn part_busy(p: &Part) -> bool {
    let r = ROOT.val();
    // 根をディスクに見つけていなければ、長さは u64::MAX のまま
    r.len != u64::MAX && (r.disk, r.num) == (p.disk, p.num) || OPENS.get().contains(&(p.disk, p.num, true)) || crate::swap::uses_part(p)
}

/// 区画 p の sector から count セクタを捨てるか (zero) 0 にする (BLKDISCARD と BLKZEROOUT のなかみ)。使っている区画
/// (自分も (口が O_EXCL のもの (mine) でなければ)、重なるほかの区画も) にかかれば EBUSY。aios はページのキャッシュでなく使っているかで決める (Linux の
/// truncate_bdev_range は、つかめなければキャッシュのページを捨てられるときだけ進む)。捨てるのは virtio-blk と NVMe
/// (ほかは EOPNOTSUPP)。0 にするのは WRITE_ZEROES (NVMe は Write Zeroes) か、なければ 0 を書く (Linux の
/// blkdev_issue_zeroout の blkdev_issue_zero_pages)
fn discard_part(p: &Part, mine: bool, sector: u64, count: u64, zero: bool) -> Result<(), i64> {
    const EOPNOTSUPP: i64 = 95;
    let (s, e) = (p.start + sector, p.start + sector + count);
    if disk_parts(p.disk).iter().any(|q| q.start < e && s < q.start.saturating_add(q.len) && part_busy(q) && !(mine && q.num == p.num)) {
        return Err(-EBUSY);
    }
    if read_only(p) {
        return Err(-1);
    }
    let _p = crate::prof::span("block:discard");
    let t0 = crate::timer::uptime_ns();
    let hw = match dev() {
        // 大きなディスクでは長くかかることがあるので、眠って待つ (使っている区画にはかからない)
        Ok(Dev::Virtio) if p.disk == 0 => virtio_blk::discard(0, s, count, zero),
        Ok(Dev::Nvme) if p.disk == 0 => nvme_discard(p, s, count, zero),
        _ if p.disk != 0 && !zero => gd_discard(p, s, count),
        _ => Err(-EOPNOTSUPP),
    };
    if let Err(e) = hw {
        failed(p, if zero { 9 } else { 3 }, s, e);
    }
    match hw {
        Err(e) if e == -EOPNOTSUPP && zero => {}
        r => return r.map(|n| count_hw(p, zero, s, count, n, t0)),
    }
    let buf = alloc::vec![0u8; BLK_CHUNK];
    let mut done = 0;
    while done < count {
        let n = (count - done).min((BLK_CHUNK / SECTOR) as u64);
        part_write(p, sector + done, &buf[..n as usize * SECTOR], true)?;
        done += n;
        // (Linux の BLKDEV_ZERO_KILLABLE)
        if crate::proc::current().killed {
            return Err(-4);
        }
    }
    Ok(())
}

/// NVMe の捨てる・0 にする (nvme::discard) を、queue/ の discard_max_bytes と discard_granularity を入れた上限で。
/// 出したコマンドの数を返す
fn nvme_discard(p: &Part, sector: u64, count: u64, zero: bool) -> Result<u64, i64> {
    let l = limits(p);
    let max = if zero { l.zeroes_max } else { l.discard_max };
    if max == 0 {
        return Err(-95);
    }
    nvme::discard(0, sector, count, zero, max as u64, l.discard_gran as u64 / SECTOR as u64)
}

/// 足したディスクの捨てる (SATA の TRIM)。上限は nvme_discard と同じに
fn gd_discard(p: &Part, sector: u64, count: u64) -> Result<u64, i64> {
    let g = gendisk(p.disk).filter(|g| !g.dead).ok_or(-5)?;
    let (l, f) = (limits(p), g.discard.ok_or(-95)?);
    if l.discard_max == 0 {
        return Err(-95);
    }
    f(g.key, sector, count, l.discard_max as u64, l.discard_gran as u64 / SECTOR as u64)
}

/// 区画 p の sector から count セクタを捨てる (ext4 の FITRIM。空きのブロックだけなので、使っているかは見ない)。
/// 捨てられるのは virtio-blk と NVMe、SATA (ほかは EOPNOTSUPP)。眠って待つ: そのあいだ、ほかの人がそこを取らないようにするのは
/// 呼ぶ人 (ExtFs::trimming)
pub fn discard_free(p: &Part, sector: u64, count: u64) -> Result<(), i64> {
    if sector.saturating_add(count) > p.len {
        return Err(-5);
    }
    let _p = crate::prof::span("block:discard");
    let t0 = crate::timer::uptime_ns();
    let n = match dev() {
        Ok(Dev::Virtio) if p.disk == 0 && !read_only(p) => virtio_blk::discard(0, p.start + sector, count, false),
        Ok(Dev::Nvme) if p.disk == 0 && !read_only(p) => nvme_discard(p, p.start + sector, count, false),
        _ if p.disk != 0 && !read_only(p) => gd_discard(p, p.start + sector, count),
        _ => Err(-95),
    }
    .inspect_err(|&e| failed(p, 3, p.start + sector, e))?;
    count_hw(p, false, p.start + sector, count, n, t0);
    Ok(())
}

/// ディスク disk に書きこみのキャッシュがあるか (書いたものは flush までディスクにないかもしれない。Linux の bdev_write_cache)
pub fn write_cache(disk: u8) -> bool {
    if crate::blkqueue::wc_off(crate::blkqueue::key(disk)) {
        return false;
    }
    if let Some(g) = gendisk(disk) {
        return g.wce;
    }
    match dev() {
        Ok(Dev::Virtio) => virtio_blk::writeback(0) == Some(true),
        Ok(Dev::Nvme) => nvme::ident(0).is_some_and(|i| i.vwc),
        _ => false,
    }
}

/// はじめのディスクの全体 (番号 0 の区画)
pub fn root_disk() -> Part {
    PARTS.get().first().copied().unwrap_or(Part { start: 0, len: 0, num: 0, disk: 0 })
}

pub fn root() -> Part {
    ROOT.val()
}

pub fn boot() -> Option<Part> {
    BOOT.val()
}

/// 区画の名前 (/dev/vda2 など)
pub fn part_name(p: &Part) -> String {
    if let Some(g) = gendisk(p.disk) {
        // Linux の disk_name: 名前が数字で終わるなら p をはさむ
        return match p.num {
            0 => format!("/dev/{}", g.name),
            n if g.name.ends_with(|c: char| c.is_ascii_digit()) => format!("/dev/{}p{}", g.name, n),
            n => format!("/dev/{}{}", g.name, n),
        };
    }
    let d = DEV.val();
    match (d, p.num) {
        (Some(Dev::Virtio), 0) => "/dev/vda".into(),
        (Some(Dev::Virtio), n) => format!("/dev/vda{}", n),
        (Some(Dev::Nvme), 0) => "/dev/nvme0n1".into(),
        (Some(Dev::Nvme), n) => format!("/dev/nvme0n1p{}", n),
        (Some(Dev::Sd), 0) => "/dev/mmcblk0".into(),
        (Some(Dev::Sd), n) => format!("/dev/mmcblk0p{}", n),
        (None, _) => "none".into(),
    }
}

/// ディスクがのっている virtio の装置の番号 (virtio-blk のときだけ: /sys/block/vda はその下の block/vda へのリンク)
pub fn virtio_index() -> Option<usize> {
    if DEV.val() == Some(Dev::Virtio) { virtio_blk::virtio_index() } else { None }
}

/// はじめのディスクが NVMe か
pub fn on_nvme() -> bool {
    DEV.val() == Some(Dev::Nvme)
}

/// ディスクの minor の数 (Linux の disk->minors: /sys/block/*/range。virtblk は 16、mmcblk は 8、NVMe は 0 (区画は blkext))
pub fn minors() -> u32 {
    match DEV.val() {
        Some(Dev::Virtio) => 16,
        Some(Dev::Sd) => 8,
        _ => 0,
    }
}

/// root の区画の名前 (/proc/mounts などに)
pub fn name() -> String {
    part_name(&root())
}

/// 16 進の文字列 (- は飛ばす) を 16 バイトに。足りなければ None
fn hex16(s: &str) -> Option<[u8; 16]> {
    let digits: alloc::vec::Vec<u8> = s.bytes().filter(|&c| c != b'-').collect();
    if digits.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(core::str::from_utf8(&digits[i * 2..i * 2 + 2]).ok()?, 16).ok()?;
    }
    Some(out)
}

/// root= で選ぶもの
enum Want {
    /// はじめのディスクの区画の番号
    Num(usize),
    /// 足したディスクの名前と区画の番号 (sda と 2、nvme1n1 と 2)
    Named(String, usize),
    /// PARTUUID (GPT の区画の GUID か、MBR のディスクの署名と番号。小文字)
    PartUuid(String),
    /// ext の UUID
    FsUuid([u8; 16]),
}

impl Want {
    /// 足したディスク (USB) も見るか
    fn added(&self) -> bool {
        !matches!(self, Want::Num(_))
    }

    /// 区画 p (PARTUUID は uuid) がそれか
    fn is(&self, p: &Part, uuid: &str) -> bool {
        match self {
            Want::Num(n) => p.disk == 0 && *n == p.num,
            Want::Named(name, n) => *n == p.num && gendisk(p.disk).is_some_and(|g| g.name == *name),
            Want::PartUuid(u) => p.num != 0 && u == uuid,
            Want::FsUuid(u) => fs_uuid(p) == Some(*u),
        }
    }
}

fn parse_root(r: &str) -> Option<Want> {
    if let Some(u) = r.strip_prefix("PARTUUID=") {
        return Some(Want::PartUuid(u.to_ascii_lowercase()));
    }
    if let Some(u) = r.strip_prefix("UUID=") {
        return hex16(u).map(Want::FsUuid);
    }
    // 最後の数字 (vda2 の 2、mmcblk0p2 の 2)
    let digits = r.len() - r.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (name, n) = r.split_at(r.len() - digits);
    let disk = name.strip_prefix("/dev/").unwrap_or("");
    if disk.starts_with("sd") || disk.starts_with("vd") && disk != "vda" {
        return Some(Want::Named(disk.into(), n.parse().unwrap_or(0)));
    }
    if let Some(nvme) = disk.strip_suffix('p').filter(|d| d.starts_with("nvme") && *d != "nvme0n1") {
        return Some(Want::Named(nvme.into(), n.parse().unwrap_or(0)));
    }
    (r.contains('p') || r.starts_with("/dev/vd")).then(|| n.parse::<usize>().ok().map(Want::Num)).flatten()
}

/// 区画の中の ext の UUID
fn fs_uuid(p: &Part) -> Option<[u8; 16]> {
    let mut sb = [0u8; SECTOR * 2];
    read_part(p, 2, &mut sb).ok()?;
    (u16::from_le_bytes([sb[56], sb[57]]) == 0xef53).then(|| sb[104..120].try_into().unwrap())
}

/// ディスクを見つけ、root と boot の区画を決める。はじめのディスク (virtio、NVMe、SD のどれか) になければ、USB の
/// ストレージからも (Linux の rootwait のように、つながるのを待って)。root があれば true
fn init() -> bool {
    let arg = crate::dtb::arg("root");
    let want = arg.and_then(parse_root);
    let all = write_all();
    // 起動の引数 (systemd の rd.modules_load と同じ) で言われたドライバか
    let early = |m: &str| crate::dtb::arg("rd.modules_load").is_some_and(|a| a.split(',').any(|x| x == m));
    // NVMe は、書いてよいのが root のディスクだけのときは、名前で言われたときだけ起こす (ほかの OS のディスクかもしれない)。
    // rd.modules_load=nvme なら、起こすだけで、root には選ばない: 読むだけのまま (ほかの OS のディスクを読むため)
    let named = arg.is_some_and(|r| r.starts_with("/dev/nvme"));
    let look = !named && !all && early("nvme");
    let (nv, vd) = ((named || all || look) && nvme::init(), virtio_blk::init());
    let dev = if nv && (named || !vd) {
        Some(Dev::Nvme)
    } else if vd {
        Some(Dev::Virtio)
    } else if sd::init() {
        Some(Dev::Sd)
    } else {
        None
    };
    if !named && !all && !look && crate::pci::devs().iter().any(|d| d.class == 0x010802) {
        println!("block: leaving the NVMe disk alone (rd.modules_load=nvme to read it, aios.disks=all or root=/dev/nvme0n1pN to use it)");
    }
    // SATA も、起動のときに起こすのは、みなに書いてよいときか、rd.modules_load=ahci のときだけ。ほかは modprobe ahci で
    if crate::pci::devs().iter().any(|d| d.class == 0x010601) {
        if all || early("ahci") {
            crate::ahci::init();
        } else if want.as_ref().is_some_and(Want::added) {
            println!("block: leaving the SATA disks alone (rd.modules_load=ahci or aios.disks=all to use them)");
        }
    }
    (0..nvme::count()).for_each(|k| nvme::set_writable(k, all));
    let mut root = None;
    if let Some(d) = dev {
        DEV.set(Some(d));
        RO0.store(!all as u32, Ordering::Relaxed);
        root = scan_first(d, want.as_ref()).filter(|_| !(look && d == Dev::Nvme));
    }
    if look && nv {
        println!("block: the NVMe disk is read-only");
    }
    // ルートのディスクのほかの virtio-blk と NVMe は、足したディスクに
    ((dev == Some(Dev::Virtio)) as usize..virtio_blk::count()).for_each(|k| add_more(Dev::Virtio, k));
    ((dev == Some(Dev::Nvme)) as usize..nvme::count()).for_each(|k| add_more(Dev::Nvme, k));
    if root.is_none() && want.as_ref().is_some_and(Want::added) {
        root = added_root(want.as_ref().unwrap(), look);
    }
    match &root {
        Some((r, b)) => {
            println!("block: root {} (sector {})", part_name(r), r.start);
            ROOT.set(*r);
            if let Some(b) = b {
                println!("block: boot {} (sector {})", part_name(b), b.start);
                BOOT.set(Some(*b));
            }
            // root のあるディスクには書いてよい
            set_read_only(&Part { num: 0, ..*r }, false);
        }
        None if want.is_some() => println!("block: {} not found", arg.unwrap_or("")),
        None => {}
    }
    root.is_some()
}

/// ドライバ d の k 番目のディスクを、足したディスクに
fn add_more(d: Dev, k: usize) {
    let (name, major, sectors, lim) = match d {
        Dev::Nvme => (format!("nvme{}n1", k), NVME_MAJOR, nvme::capacity(k), nvme::limits(k)),
        _ => (disk_letters("vd", k as u32), VD_MAJOR, virtio_blk::capacity(k), virtio_blk::limits(k)),
    };
    let (Some(sectors), Some(lim)) = (sectors, lim) else { return };
    let hw = drv_hw(Some(d), k, &lim);
    let g = Gendisk {
        name,
        major,
        first_minor: k as u32 * 16,
        ro: d == Dev::Virtio && virtio_blk::ro(k),
        parts: alloc::vec![],
        key: k,
        read: match d {
            Dev::Nvme => |k, s, b, sleep| if sleep { nvme::read_wait(k, s, b) } else { nvme::read(k, s, b) },
            _ => |k, s, b, sleep| if sleep { virtio_blk::read_wait(k, s, b) } else { virtio_blk::read(k, s, b) },
        },
        write: match d {
            Dev::Nvme => |k, s, b, sleep| if sleep { nvme::write_wait(k, s, b) } else { nvme::write(k, s, b) },
            _ => |k, s, b, sleep| if sleep { virtio_blk::write_wait(k, s, b) } else { virtio_blk::write(k, s, b) },
        },
        pages: match d {
            Dev::Nvme => nvme::rw_pages,
            _ => |k, s, pages, each, write, sleep| {
                let n = virtio_blk::max_segs(k);
                pages.chunks(n).zip(0..).try_for_each(|(c, i)| virtio_blk::rw_pages(k, s + (i * n * each / SECTOR) as u64, c, each, write, sleep))
            },
        },
        flush: match d {
            Dev::Nvme => |k, sleep| nvme::flush(k, sleep).map(|_| ()),
            _ => |k, sleep| virtio_blk::flush(k, sleep).map(|_| ()),
        },
        discard: match d {
            _ if lim.discard_max == 0 => None,
            Dev::Nvme => Some(|k, s, n, max, gran| nvme::discard(k, s, n, false, max, gran)),
            _ => Some(|k, s, n, _, _| virtio_blk::discard(k, s, n, false)),
        },
        ro_set: 0,
        wce: hw.wc,
        info: alloc::vec![],
        io: alloc::vec![],
        hw,
        seq: 0,
        dead: false,
        hidden: None,
        lost: 0,
        opens: 0,
        release: |_| {},
    };
    add_disk(g, sectors);
}

/// はじめのディスク d の区画を見て、root と boot を選ぶ。root= がなければ、区画のない ext はディスク全体、あれば
/// Linux のファイルシステムのはじめのもの
fn scan_first(d: Dev, want: Option<&Want>) -> Option<(Part, Option<Part>)> {
    let whole = match d {
        Dev::Virtio => virtio_blk::capacity(0),
        Dev::Nvme => nvme::capacity(0),
        Dev::Sd => None,
    };
    if let Some(n) = whole {
        PARTS.get().push(Part { start: 0, len: n, num: 0, disk: 0 });
        INFO.get().push(Info::NONE);
    }
    let mut sb = [0u8; SECTOR];
    if want.is_none() && raw_read(d, 2, &mut sb).is_ok() && u16::from_le_bytes([sb[56], sb[57]]) == 0xef53 {
        return Some((Part { len: whole.unwrap_or(u64::MAX), ..ROOT.val() }, None));
    }
    let (mut root, mut boot) = (None, None);
    let spl = match d {
        Dev::Nvme => (nvme::lba_size(0) / SECTOR) as u64,
        _ => 1,
    };
    for f in ptable::scan(&|s, b| raw_read(d, s, b), whole.unwrap_or(u64::MAX), spl).unwrap_or_default() {
        let p = Part { start: f.start, len: f.len, num: f.num, disk: 0 };
        if root.is_none() && want.map_or(f.info.kind == Kind::Root, |w| w.is(&p, &f.info.uuid)) {
            root = Some(p);
        }
        if boot.is_none() && f.info.kind == Kind::Boot {
            boot = Some(p);
        }
        PARTS.get().push(p);
        INFO.get().push(f.info);
    }
    root.map(|r| (r, boot))
}

/// 足したディスク (SATA と USB のストレージなど。look なら NVMe はのぞく) から root を探す: なければ USB を起こし、つながるのを待つ
fn added_root(want: &Want, look: bool) -> Option<(Part, Option<Part>)> {
    const WAIT_MS: u64 = 10_000;
    let mut seen = 0;
    let mut look = || {
        for (_, g) in gendisks().skip(seen) {
            seen += 1;
            if look && g.major == NVME_MAJOR {
                continue;
            }
            if let Some(i) = g.parts.iter().zip(&g.info).position(|(p, i)| want.is(p, &i.uuid)) {
                let boot = g.parts.iter().zip(&g.info).find(|(_, i)| i.kind == Kind::Boot).map(|(p, _)| *p);
                return Some((g.parts[i], boot));
            }
        }
        None
    };
    // もう見えているもの (SATA) にあれば、USB は待たない
    if let Some(r) = look() {
        return Some(r);
    }
    if !crate::usbstor::init() {
        return None;
    }
    let end = crate::timer::uptime_ns() + WAIT_MS * 1_000_000;
    loop {
        if let Some(r) = look() {
            return Some(r);
        }
        if crate::timer::uptime_ns() > end {
            return None;
        }
        crate::usb::hub_work();
        core::hint::spin_loop();
    }
}

// ---- 開いたディスクや区画 (file::Kind::Ops。Linux の def_blk_fops)。セクタに合わないところは読んでから書く ----

/// 1 回の読み書きの大きさ
const BLK_CHUNK: usize = 64 * 1024;

/// 区画のバイト数 (外したディスクの全体は 0: Linux の blk_mark_disk_dead の set_capacity。区画はそのまま)
pub fn blk_size(p: &Part) -> usize {
    if p.num == 0 && gendisk(p.disk).is_some_and(|g| g.dead) {
        return 0;
    }
    now(p).len as usize * SECTOR
}

/// ディスクを開いて読み書きするところ (read、write): プロセスの中なら、眠って待つ (前は大きなロックを持ったまま回ったので、
/// dd や mkfs のあいだ、ほかが止まった)
fn may_sleep() -> bool {
    crate::proc::try_current().is_some() && crate::smp::holding() && !crate::proc::awake_on()
}

fn blk_read(p: &Part, off: usize, dst: &mut [u8]) -> Result<usize, i64> {
    let p = &now(p);
    let n = dst.len().min(blk_size(p).saturating_sub(off));
    let sleep = may_sleep();
    let mut sec = [0u8; SECTOR];
    let mut done = 0;
    while done < n {
        let pos = off + done;
        let (s, skip) = ((pos / SECTOR) as u64, pos % SECTOR);
        if skip == 0 && n - done >= SECTOR {
            let len = ((n - done) / SECTOR * SECTOR).min(BLK_CHUNK);
            part_read(p, s, &mut dst[done..done + len], sleep)?;
            done += len;
        } else {
            part_read(p, s, &mut sec, sleep)?;
            let len = (SECTOR - skip).min(n - done);
            dst[done..done + len].copy_from_slice(&sec[skip..skip + len]);
            done += len;
        }
    }
    Ok(n)
}

fn blk_write(p: &Part, off: usize, src: &[u8]) -> Result<usize, i64> {
    let p = &now(p);
    const ENOSPC: i64 = 28;
    let n = src.len().min(blk_size(p).saturating_sub(off));
    if n == 0 && !src.is_empty() {
        return Err(-ENOSPC);
    }
    let sleep = may_sleep();
    let mut sec = [0u8; SECTOR];
    let mut done = 0;
    while done < n {
        let pos = off + done;
        let (s, skip) = ((pos / SECTOR) as u64, pos % SECTOR);
        if skip == 0 && n - done >= SECTOR {
            let len = ((n - done) / SECTOR * SECTOR).min(BLK_CHUNK);
            part_write(p, s, &src[done..done + len], sleep)?;
            done += len;
        } else {
            // セクタの一部: 読んでから書く
            part_read(p, s, &mut sec, sleep)?;
            let len = (SECTOR - skip).min(n - done);
            sec[skip..skip + len].copy_from_slice(&src[done..done + len]);
            part_write(p, s, &sec, sleep)?;
            done += len;
        }
    }
    Ok(n)
}

/// ディスクや区画のノード (major, minor) を開く (register_blkdev のもの)。flags は open の flags
pub fn open_dev(ma: u32, mi: u32, flags: u32) -> Option<Result<crate::file::Kind, i64>> {
    let p = part_of_dev(ma, mi)?;
    Some(DiskRef::new(&p, flags & crate::file::O_EXCL != 0).map(|r| crate::file::Kind::Ops(alloc::rc::Rc::new(BlockFile(p, r, flags & 3 != 0)))))
}

/// 開いたディスクや区画 (/dev/vda2 など)。閉じるまでディスクをつかむ (DiskRef)
/// (区画、つかみ、書けるように開いたか: Linux の BLK_OPEN_WRITE)
pub struct BlockFile(Part, DiskRef, bool);

/// 開いたあとに BLKPG で大きさが変わったかもしれない区画の、いまのもの
fn now(p: &Part) -> Part {
    lists(p.disk).and_then(|(l, _)| l.iter().find(|q| (q.num, q.start) == (p.num, p.start)).copied()).unwrap_or(*p)
}

impl crate::file::FileOps for BlockFile {
    fn describe(&self) -> String {
        part_name(&self.0)
    }
    fn class(&self) -> usize {
        7
    }
    fn opened(&self) -> bool {
        true
    }
    fn seekable(&self) -> bool {
        true
    }
    fn positional(&self) -> bool {
        true
    }
    fn nowait(&self) -> bool {
        true
    }
    fn lockable(&self) -> bool {
        true
    }
    fn pollable(&self) -> bool {
        false
    }
    fn read_at(&self, pos: usize, dst: &mut [u8]) -> Result<usize, i64> {
        blk_read(&self.0, pos, dst)
    }
    fn write_at(&self, pos: usize, src: &[u8]) -> Result<usize, i64> {
        // Linux の blkdev_write_iter
        if read_only(&self.0) {
            return Err(-1);
        }
        blk_write(&self.0, pos, src)
    }
    fn size(&self) -> Option<i64> {
        Some(blk_size(&self.0) as i64)
    }
    fn bdev(&self) -> Option<(bool, u32)> {
        Some((read_only(&self.0), SECTOR as u32))
    }
    fn atomic_unit(&self) -> Option<(u32, u32)> {
        part_atomic(&self.0).map(|a| (a.unit_min, a.unit_max))
    }
    fn dio_align(&self) -> Option<(u32, u32)> {
        let l = limits(&self.0);
        Some((l.dma_align + 1, l.logical))
    }
    fn fsync(&self) -> Result<(), i64> {
        flush(&self.0, true)
    }
    fn write_atomic(&self, pos: u64, segs: usize, addr: usize, len: usize, direct: bool, nowait: bool, fill: &mut dyn FnMut(&mut [u8]) -> Result<(), i64>) -> Result<usize, i64> {
        atomic_write(&self.0, pos, segs, addr, len, direct, nowait, fill)
    }
    fn stat(&self) -> crate::file::Stat {
        let (ma, mi) = dev_of_part(&self.0);
        crate::file::Stat::dev(crate::vfs::S_IFBLK | 0o660, crate::vfs::encode_dev((ma, mi)))
    }
    fn mount(&self) -> (u64, bool) {
        crate::file::dev_mount(&self.describe())
    }
    fn poll_mask(&self) -> Option<u32> {
        // POLLIN | POLLOUT | POLLRDNORM | POLLWRNORM (いつでも読み書きできる)
        Some(0x1 | 0x4 | 0x40 | 0x100)
    }
    fn poll_keys(&self) -> Option<alloc::vec::Vec<usize>> {
        Some(alloc::vec![])
    }
    /// BLKGETSIZE64 (バイト数)、BLKGETSIZE (セクタ数)、ディスクの形 (BLKSSZGET、BLKPBSZGET、BLKIOMIN、BLKIOOPT、
    /// BLKALIGNOFF、BLKDISCARDZEROES (いつも 0) と HDIO_GETGEO (getgeo と区画の始まり))、BLKBSZGET (Linux の
    /// set_init_blocksize: 論理ブロックから、大きさが割りきれるあいだ 2 倍に、ページまで)、BLKROGET と BLKROSET (書けないか)、
    /// 捨てる (BLKDISCARD)、0 にする (BLKZEROOUT)、消す (BLKSECDISCARD: できない)、先読みのセクタ数 (BLKRAGET と
    /// BLKFRAGET、BLKRASET と BLKFRASET は CAP_SYS_ADMIN で: Linux の bdi の ra_pages。queue/ と bdi の read_ahead_kb と
    /// 同じもの: blkqueue.rs)
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        const BLKRRPART: u64 = 0x125f;
        const BLKFLSBUF: u64 = 0x1261;
        const BLKPG: u64 = 0x1269;
        const BLKGETDISKSEQ: u64 = 0x80081280;
        const BLKGETZONESZ: u64 = 0x80041284;
        const BLKGETNRZONES: u64 = 0x80041285;
        const BLKROSET: u64 = 0x125d;
        const BLKROGET: u64 = 0x125e;
        const BLKGETSIZE: u64 = 0x1260;
        const BLKRASET: u64 = 0x1262;
        const BLKRAGET: u64 = 0x1263;
        const BLKFRASET: u64 = 0x1264;
        const BLKFRAGET: u64 = 0x1265;
        const BLKSSZGET: u64 = 0x1268;
        const BLKDISCARD: u64 = 0x1277;
        const BLKIOMIN: u64 = 0x1278;
        const BLKIOOPT: u64 = 0x1279;
        const BLKALIGNOFF: u64 = 0x127a;
        const BLKPBSZGET: u64 = 0x127b;
        const BLKDISCARDZEROES: u64 = 0x127c;
        const BLKSECDISCARD: u64 = 0x127d;
        const BLKZEROOUT: u64 = 0x127f;
        const BLKBSZGET: u64 = 0x80081270;
        const BLKGETSIZE64: u64 = 0x80081272;
        const HDIO_GETGEO: u64 = 0x0301;
        const EBADF: i64 = 9;
        const EFAULT: i64 = 14;
        const EINVAL: i64 = 22;
        const ENOTTY: i64 = 25;
        const EOPNOTSUPP: i64 = 95;
        let out = |b: &[u8]| crate::proc::current().pt().copy_out(arg, b).ok_or(-EFAULT).map(|_| 0);
        let u32_out = |v: u32| out(&v.to_le_bytes());
        // [start, len] (バイト)
        let range = || {
            let mut b = [0u8; 16];
            crate::proc::current().pt().copy_in(&mut b, arg).ok_or(-EFAULT)?;
            Ok::<_, i64>((u64::from_le_bytes(b[..8].try_into().unwrap()), u64::from_le_bytes(b[8..].try_into().unwrap())))
        };
        let lim = limits(&self.0);
        let size = blk_size(&self.0) as u64;
        let ro = read_only(&self.0);
        Some(match req {
            BLKGETSIZE64 => out(&size.to_le_bytes()),
            BLKGETSIZE => out(&(size / SECTOR as u64).to_le_bytes()),
            BLKSSZGET => u32_out(lim.logical),
            BLKPBSZGET => u32_out(lim.physical),
            BLKIOMIN => u32_out(lim.io_min),
            BLKIOOPT => u32_out(lim.io_opt),
            BLKALIGNOFF => u32_out(alignment_offset(&self.0)),
            BLKDISCARDZEROES => u32_out(0),
            BLKBSZGET => {
                let mut b = lim.logical as u64;
                while b < crate::memlayout::PGSIZE as u64 && size & b == 0 {
                    b <<= 1;
                }
                u32_out(b as u32)
            }
            // 区画の表を読みなおす、区画を 1 つ変える: ディスク全体にだけ
            BLKRRPART | BLKPG if !crate::proc::current().cred.has_cap(crate::cred::CAP_SYS_ADMIN) => Err(-13),
            BLKRRPART if self.0.num != 0 => Err(-EINVAL),
            BLKRRPART => rescan(self.0.disk, self.1.2).map(|_| 0),
            BLKPG => (|| {
                // struct blkpg_ioctl_arg (op, flags, datalen, data) と struct blkpg_partition (start, length, pno, 名前 2 つ)
                let (mut a, mut b) = ([0u8; 24], [0u8; 152]);
                crate::proc::current().pt().copy_in(&mut a, arg).ok_or(-EFAULT)?;
                crate::proc::current().pt().copy_in(&mut b, usize::from_le_bytes(a[16..].try_into().unwrap())).ok_or(-EFAULT)?;
                if self.0.num != 0 {
                    return Err(-EINVAL);
                }
                let n = |at: usize| i64::from_le_bytes(b[at..at + 8].try_into().unwrap());
                let num = i32::from_le_bytes(b[16..20].try_into().unwrap());
                change_part(self.0.disk, i32::from_le_bytes(a[..4].try_into().unwrap()), num, (n(0), n(8))).map(|_| 0)
            })(),
            // ためている書きはないので、ディスクの中のキャッシュだけ (Linux の blkdev_flushbuf)
            BLKFLSBUF if !crate::proc::current().cred.has_cap(crate::cred::CAP_SYS_ADMIN) => Err(-13),
            BLKFLSBUF => flush(&self.0, true).map(|_| 0),
            BLKGETDISKSEQ => out(&gendisk(self.0.disk).map_or(1, |g| g.seq).to_le_bytes()),
            // ゾーンのあるディスクではない
            BLKGETZONESZ | BLKGETNRZONES => u32_out(0),
            // Linux の blkdev_roset
            BLKROSET => (|| {
                if !crate::proc::current().cred.has_cap(crate::cred::CAP_SYS_ADMIN) {
                    return Err(-13);
                }
                let mut b = [0u8; 4];
                crate::proc::current().pt().copy_in(&mut b, arg).ok_or(-EFAULT)?;
                set_read_only(&self.0, b != [0; 4]);
                Ok(0)
            })(),
            BLKROGET => out(&(ro as i32).to_le_bytes()),
            // 先読みのセクタ数 (Linux の bdi の ra_pages: queue/read_ahead_kb と同じもの。arg が 0 なら EINVAL)。
            // BLKRASET は CAP_SYS_ADMIN でなければ EACCES (区画からでもディスクのもの)
            BLKRAGET | BLKFRAGET if arg == 0 => Err(-EINVAL),
            BLKRAGET | BLKFRAGET => out(&crate::blkqueue::ra_sectors(crate::blkqueue::key(self.0.disk), &queue_hw(self.0.disk)).to_le_bytes()),
            BLKRASET | BLKFRASET => {
                if !crate::proc::current().cred.has_cap(crate::cred::CAP_SYS_ADMIN) {
                    Err(-13)
                } else {
                    crate::blkqueue::set_ra_sectors(crate::blkqueue::key(self.0.disk), &queue_hw(self.0.disk), arg as u64);
                    Ok(0)
                }
            }
            // Linux の blk_ioctl_discard: 捨てられなければ EOPNOTSUPP、書けるように開いていなければ EBADF、書けない
            // ディスクは EPERM、範囲は論理ブロックにそろって 0 でなく、大きさの中 (blk_validate_byte_range)
            BLKDISCARD => (|| {
                let (start, len) = range()?;
                if lim.discard_max == 0 {
                    return Err(-EOPNOTSUPP);
                }
                if !self.2 {
                    return Err(-EBADF);
                }
                if ro {
                    return Err(-1);
                }
                let mask = lim.logical as u64 - 1;
                if (start | len) & mask != 0 || len == 0 || start.checked_add(len).is_none_or(|e| e > size) {
                    return Err(-EINVAL);
                }
                discard_part(&self.0, self.1.2, start / SECTOR as u64, len / SECTOR as u64, false).map(|_| 0)
            })(),
            // Linux の blk_ioctl_secure_erase: virtio-blk の SECURE_ERASE は話しあわないので EOPNOTSUPP
            BLKSECDISCARD => Err(if self.2 { -EOPNOTSUPP } else { -EBADF }),
            // Linux の blk_ioctl_zeroout: 書けるように開いていなければ EBADF、範囲は 512 にそろって大きさの中、
            // 論理ブロックにもそろう (blkdev_issue_zeroout)
            BLKZEROOUT => (|| {
                if !self.2 {
                    return Err(-EBADF);
                }
                let (start, len) = range()?;
                let end = start.wrapping_add(len).wrapping_sub(1);
                if (start | len) & 511 != 0 || end >= size || end < start {
                    return Err(-EINVAL);
                }
                if (start | len) & (lim.logical as u64 - 1) != 0 {
                    return Err(-EINVAL);
                }
                discard_part(&self.0, self.1.2, start / SECTOR as u64, len / SECTOR as u64, true).map(|_| 0)
            })(),
            HDIO_GETGEO => {
                let (h, s, c) = getgeo(&self.0);
                let mut geo = [0u8; 16];
                geo[0] = h as u8;
                geo[1] = s as u8;
                geo[2..4].copy_from_slice(&(c as u16).to_le_bytes());
                geo[8..16].copy_from_slice(&self.0.start.to_le_bytes());
                out(&geo)
            }
            _ => Err(-ENOTTY),
        })
    }
}
