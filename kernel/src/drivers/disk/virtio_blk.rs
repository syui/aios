// virtio-blk。要求は DEPTH まで並べて出す (blkq.rs の札)。1 つの要求は輪の記述子 1 つで、札ごとの 1 ページの表 (INDIRECT_DESC:
// 頭、そのあとに中身のかたまり (ページなど) を 1 つ以上、最後が答え) をさす: 254 ページまで (デバイスの seg_max まで)、写さずに
// そのまま渡せる (Linux の scatter-gather と同じ)。INDIRECT_DESC のないデバイスでは、輪にじかに並べて 1 度に 1 つ。
// デバイスが seg_max を言わなければ、Linux と同じく 1 つずつ (写して書く)。
// 終わるのを待つのは 2 通り:
//   ふつう: 大きなロックを持ったまま、終わるまで回る (ポーリング)
//   read_wait / write_wait (眠ってよいと分かっているところ、ext4 の読むだけの道と眠って書く書き出し): 眠って、
//     割り込みで起こしてもらう。
//     眠っているあいだ、大きなロックはほかの CPU が使える (キャッシュにないファイルを読むあいだ、
//     ほかのシステムコールが止まっていた)
// 眠っている人の要求が終わっていれば、回る人 (眠れないところ) も見とどけて起こす。
// 割り込みが来なくても止まらないように、タイマ (cpu0) でも終わりを見る。
// 書きこみのキャッシュ (Linux と同じく FLUSH と CONFIG_WCE を話しあう): 話しあわないと QEMU は書くたびにキャッシュを
// ディスクへ書き出す (書きぬけ)。話しあえば書いたものはキャッシュにためて、flush (T_FLUSH) で書き出す: ジャーナルの順
// (jbd2.rs) と fsync のおわり (extfs.rs)。/sys の cache_type で書きぬけにもできる (設定の writeback)
// ディスクの形 (Limits: Linux の virtblk_read_limits と同じく GEOMETRY、BLK_SIZE、TOPOLOGY、DISCARD、WRITE_ZEROES を
// 話しあって設定から読む) は ioctl (block.rs) と /sys の queue/ に。DISCARD と WRITE_ZEROES は 1 つの範囲の要求で
// (discard: BLKDISCARD、BLKZEROOUT と ext4 の FITRIM)
use alloc::vec::Vec;
use crate::blkq::{self, BlkQ, Span};
use crate::block::{Limits, Unflushed};
use crate::cell::Bkl;
use crate::memlayout::v2p;
use crate::virtio::{self, Desc, Mmio, Queue, DESC_INDIRECT, DESC_NEXT, DESC_WRITE};

const DEVICE_BLOCK: u32 = 2;
const T_IN: u32 = 0;
const T_OUT: u32 = 1;
const T_FLUSH: u32 = 4;
const T_DISCARD: u32 = 11;
const T_WRITE_ZEROES: u32 = 13;
/// 1 つの要求のかたまりの数の上限 (設定の 12 バイトめの seg_max) を言う
const F_SEG_MAX: u64 = 1 << 2;
/// 設定の 16 バイトめに形 (cylinders、heads、sectors: HDIO_GETGEO) がある
const F_GEOMETRY: u64 = 1 << 4;
/// 読むだけのディスク (VIRTIO_BLK_F_RO)
const F_RO: u64 = 1 << 5;
/// 設定の 20 バイトめに logical_block_size (blk_size) がある
const F_BLK_SIZE: u64 = 1 << 6;
/// 書きこみのキャッシュがあり、T_FLUSH でディスクへ書き出せる (VIRTIO_BLK_F_FLUSH)
const F_FLUSH: u64 = 1 << 9;
/// キャッシュを使うか (設定の writeback) をドライバが変えられる (VIRTIO_BLK_F_CONFIG_WCE)
const F_CONFIG_WCE: u64 = 1 << 11;
/// 設定の 24 バイトめから physical_block_exp、alignment_offset、min_io_size、opt_io_size がある
const F_TOPOLOGY: u64 = 1 << 10;
/// T_DISCARD と T_WRITE_ZEROES (設定の 36 バイトめからそれぞれの上限)
const F_DISCARD: u64 = 1 << 13;
const F_WRITE_ZEROES: u64 = 1 << 14;
/// 記述子の表を 1 つの記述子から指せる (virtio.rs の probe がいつも話しあう)
const F_INDIRECT_DESC: u64 = 1 << 28;
/// 設定の writeback のところ (struct virtio_blk_config の wce)
const CFG_WCE: usize = 32;

pub const SECTOR: usize = 512;

#[repr(C)]
struct ReqHeader {
    typ: u32,
    reserved: u32,
    sector: u64,
}

/// T_DISCARD と T_WRITE_ZEROES の中身の 1 つの範囲 (struct virtio_blk_discard_write_zeroes。16 にそろえて、ページを
/// またがない)
#[repr(C, align(16))]
struct Range {
    sector: u64,
    num: u32,
    flags: u32,
}

/// 設定から形を読む (Linux の virtblk_read_limits と virtblk_getgeo。話しあわなかったものと 0 は Linux の
/// blk_validate_limits の既定)。feats は話しあった機能、segs は 1 つの要求のかたまりの数、max は装置の言うキューの上限。
/// depth は Linux の virtblk_probe の queue_depth: Linux は輪を上限の大きさで作り、INDIRECT_DESC があれば記述子の数のまま、
/// なければ半分。aios の輪は 1 ページ (256) までで要求も DEPTH までだが、/sys の nr_requests などは Linux と同じ数に
fn read_limits(mmio: &Mmio, feats: u64, segs: usize, max: usize) -> Limits {
    let depth = if feats & F_INDIRECT_DESC != 0 { max } else { max / 2 };
    let has = |f: u64| feats & f != 0;
    let logical = if has(F_BLK_SIZE) { mmio.config32(20) } else { SECTOR as u32 };
    let logical = if logical.is_power_of_two() && (SECTOR as u32..=4096).contains(&logical) { logical } else { SECTOR as u32 };
    let topo = |v: u32| if has(F_TOPOLOGY) && v != 0 { logical.saturating_mul(v) } else { 0 };
    let (exp, align) = (mmio.config8(24) as u32, mmio.config8(25) as u32);
    let physical = if has(F_TOPOLOGY) && exp != 0 && exp < 16 { logical << exp } else { logical };
    let io_min = topo(mmio.config16(26) as u32).max(physical);
    let io_opt = topo(mmio.config32(28));
    let align = topo(align) & (physical - 1);
    let (mut discard_gran, mut discard_max, mut discard_segs) = (0, 0, 0);
    if has(F_DISCARD) {
        let (max, seg, gran) = (mmio.config32(36), mmio.config32(40), mmio.config32(44));
        discard_max = if max != 0 { max } else { u32::MAX };
        discard_segs = if seg != 0 { seg } else { segs as u32 }.min(256);
        discard_gran = if gran != 0 { gran.saturating_mul(512) } else { logical };
    }
    let zeroes_max = match mmio.config32(48) {
        _ if !has(F_WRITE_ZEROES) => 0,
        0 => u32::MAX,
        v => v,
    };
    let geometry = has(F_GEOMETRY).then(|| (mmio.config16(16), mmio.config8(18), mmio.config8(19)));
    Limits {
        logical,
        physical,
        align,
        io_min,
        io_opt,
        segments: segs as u32,
        depth: depth as u32,
        discard_gran,
        discard_max,
        discard_segs,
        zeroes_max,
        geometry,
        dma_align: logical - 1,
        integrity_segs: 0,
        virt_boundary: 0,
        zeroes_unmap: 0,
        atomic: None,
    }
}

struct Disk {
    mmio: Mmio,
    q: Queue,
    capacity: u64,
    /// 1 つの要求に入れる中身のかたまりの数の上限 (キューの大きさ - 2 と、デバイスの seg_max の小さいほう)
    segs: usize,
    /// FLUSH と CONFIG_WCE を話しあったか
    flush: bool,
    wce: bool,
    /// 書きこみのキャッシュを使っているか (Linux の virtblk_get_cache_mode)
    writeback: bool,
    ro: bool,
    lim: Limits,
    unflushed: Unflushed,
    /// 出ている要求と、札ごとの記述子の表 (1 ページ。INDIRECT_DESC がなければ空で、札は 1 つ)
    bq: BlkQ<()>,
    tables: Vec<*mut Desc>,
}

/// 並べて出す要求の数の上限 (輪の大きさまで)
const DEPTH: usize = 64;

/// 見つけたもの (vda、vdb …)。k はこの中の位置
static DISKS: Bkl<Vec<Disk>> = Bkl::new(Vec::new());

/// 見つかったら true
pub fn init() -> bool {
    for n in 0..virtio::devices().iter().filter(|d| d.id == DEVICE_BLOCK).count() {
        if bring_up(n) && count() == 1 {
            crate::timer::every(1, poll);
        }
    }
    count() > 0
}

/// 読むだけのものか
pub fn ro(k: usize) -> bool {
    DISKS.get().get(k).is_some_and(|d| d.ro)
}

/// 使えるものの数
pub fn count() -> usize {
    DISKS.get().len()
}

/// n 番目の virtio-blk を使えるようにしたら true
fn bring_up(n: usize) -> bool {
    let want = F_SEG_MAX | F_RO | F_GEOMETRY | F_BLK_SIZE | F_FLUSH | F_TOPOLOGY | F_CONFIG_WCE | F_DISCARD | F_WRITE_ZEROES;
    let Some((mmio, feats)) = virtio::probe_nth(DEVICE_BLOCK, want, n) else { return false };
    let max = Queue::max(&mmio, 0);
    let Some(size) = [256, 128, 64, 32, 16, 8].into_iter().find(|&n| n <= max) else { return false };
    let Some(q) = Queue::new(&mmio, 0, size) else { return false };
    virtio::ready(&mmio);
    let capacity = mmio.config64(0);
    let seg_max = if feats & F_SEG_MAX != 0 { mmio.config32(12) as usize } else { 1 };
    let segs = seg_max.clamp(1, size - 2);
    let (flush, wce) = (feats & F_FLUSH != 0, feats & F_CONFIG_WCE != 0);
    let writeback = if wce { mmio.config8(CFG_WCE) != 0 } else { flush };
    let lim = read_limits(&mmio, feats, segs, max);
    // 札ごとの表。ページが足りなければ、とれたぶんだけ並べる
    let mut tables = Vec::new();
    if feats & F_INDIRECT_DESC != 0 {
        while tables.len() < DEPTH.min(size)
            && let Some(p) = crate::kalloc::alloc()
        {
            tables.push(p as *mut Desc);
        }
    }
    let depth = tables.len().max(1);
    println!("virtio-blk: {}: {} MiB, {} segments a request, {} requests at once", crate::block::disk_letters("vd", count() as u32), capacity * SECTOR as u64 / (1024 * 1024), segs, depth);
    crate::irqact::request(mmio.irq, |id| {
        intr(id);
    });
    // ディスクの要求が終わっているのに割り込みが来ていなければ (眠って待つ人を起こす): tick ごとに見とどける
    DISKS.get().push(Disk { mmio, q, capacity, segs, flush, wce, writeback, ro: feats & F_RO != 0, lim, unflushed: Unflushed::new(), bq: BlkQ::new(depth), tables });
    true
}

/// ディスクのセクタ数
pub fn capacity(k: usize) -> Option<u64> {
    DISKS.get().get(k).map(|d| d.capacity)
}

/// virtio のバスでの番号 (virtioN の N: /sys の block/vda はその下)
pub fn virtio_index() -> Option<usize> {
    DISKS.get().first().and_then(|d| crate::virtio::index_of(d.mmio.base))
}

#[track_caller]
fn disk(k: usize) -> &'static mut Disk {
    DISKS.get().get_mut(k).expect("no disk")
}


/// 終わっている要求の、出した人を起こす (大きなロックを持って)。終わったものがあれば true
fn complete(d: &mut Disk) -> bool {
    let mut got = false;
    // うまくいったかは、要求の答えのバイト (出した人が見る)
    while let Some((tag, _)) = d.q.pop_used() {
        d.bq.finish(tag as usize, ());
        got = true;
    }
    got
}

/// 割り込みの番号がこれなら受けて true
pub fn intr(irq: u32) -> bool {
    let mut mine = false;
    for d in DISKS.get().iter_mut().filter(|d| d.mmio.irq == irq) {
        d.mmio.ack();
        complete(d);
        mine = true;
    }
    mine
}

/// タイマから: 割り込みが来なかったときのため、終わっているものを見とどける
pub fn poll() {
    DISKS.get().iter_mut().for_each(|d| _ = complete(d));
}

/// 書きこみのキャッシュを使っているか (/sys の cache_type)。None はディスクがない
pub fn writeback(k: usize) -> Option<bool> {
    DISKS.get().get(k).map(|d| d.writeback)
}

/// cache_type に書けるか (CONFIG_WCE を話しあった: Linux の virtblk_attrs_are_visible)
pub fn wce_writable() -> bool {
    DISKS.get().first().is_some_and(|d| d.wce)
}

/// 書きこみのキャッシュを使うかを変える (Linux の cache_type_store: 設定の writeback に書いて、読みなおす)。使わない
/// ようにするときは、先にためたものをディスクへ (そのあと flush は出さないので)
pub fn set_writeback(on: bool) -> Result<(), i64> {
    const EINVAL: i64 = 22;
    if !wce_writable() {
        return Err(-EINVAL);
    }
    if !on {
        flush(0, false)?;
    }
    let d = disk(0);
    d.mmio.config_w8(CFG_WCE, on as u8);
    d.writeback = d.mmio.config8(CFG_WCE) != 0;
    Ok(())
}

/// 書きこみのキャッシュをディスクへ (Linux の REQ_PREFLUSH: VIRTIO_BLK_T_FLUSH)。キャッシュを使っていないか、前の flush
/// から書いていなければ何もしない。sleep なら眠って待つ
pub fn flush(k: usize, sleep: bool) -> Result<bool, i64> {
    if !DISKS.get().get(k).is_some_and(|d| d.flush && d.writeback) {
        return Ok(false);
    }
    crate::block::flush_cache(|| Ok(&mut disk(k).unflushed), sleep, || submit(k, T_FLUSH, 0, &[], Span::NONE, sleep))
}

/// ディスクの形 (init で設定から読んだもの)。None はディスクがない
pub fn limits(k: usize) -> Option<Limits> {
    DISKS.get().get(k).map(|d| d.lim)
}

/// sector から count セクタを捨てる (T_DISCARD: Linux の blkdev_issue_discard) か、0 にする (zero: T_WRITE_ZEROES。
/// 捨ててよいの印 (unmap) はつけない: Linux の BLKZEROOUT の BLKDEV_ZERO_NOUNMAP)。1 つの要求に 1 つの範囲で、上限の
/// セクタ数ずつ (分けるところは discard_granularity にそろえる)。話しあっていなければ EOPNOTSUPP。sleep なら眠って待つ
pub fn discard(k: usize, sector: u64, count: u64, zero: bool, sleep: bool) -> Result<u64, i64> {
    const EIO: i64 = 5;
    const EOPNOTSUPP: i64 = 95;
    let Some(d) = DISKS.get().get(k) else { return Err(-EIO) };
    let (max, gran, cap) = (if zero { d.lim.zeroes_max } else { d.lim.discard_max }, (d.lim.discard_gran as u64 / 512).max(1), d.capacity);
    if max == 0 {
        return Err(-EOPNOTSUPP);
    }
    if sector.checked_add(count).is_none_or(|e| e > cap) {
        return Err(-EIO);
    }
    let (mut s, end, mut reqs) = (sector, sector + count, 0);
    while s < end {
        let mut n = (end - s).min(max as u64);
        if !zero && s + n < end && n > (s + n) % gran {
            n -= (s + n) % gran;
        }
        let mut r = Range { sector: s, num: n as u32, flags: 0 };
        let range = [(&mut r as *mut Range as *mut u8, size_of::<Range>())];
        submit(k, if zero { T_WRITE_ZEROES } else { T_DISCARD }, 0, &range, Span::new(s, n, true), sleep)?;
        s += n;
        reqs += 1;
    }
    Ok(reqs)
}

/// 1 つの要求に入れられる中身のかたまりの数 (頭と答えの記述子をのぞく)
pub fn max_segs(k: usize) -> usize {
    DISKS.get().get(k).map_or(1, |d| d.segs)
}

/// buf (カーネルのメモリ、SECTOR の倍数) と sector から読み書きする。sleep なら眠って待つ
fn rw(k: usize, sector: u64, buf: *mut u8, len: usize, write: bool, sleep: bool) -> Result<(), i64> {
    rw_segs(k, sector, &[(buf, len)], write, sleep)
}

/// segs (カーネルのメモリのかたまり (はじめ, 長さ)。あわせて SECTOR の倍数、max_segs こまで) をつづけて、sector から
/// 読み書きする
fn rw_segs(k: usize, sector: u64, segs: &[(*mut u8, usize)], write: bool, sleep: bool) -> Result<(), i64> {
    const EIO: i64 = 5;
    let d = disk(k);
    let len: usize = segs.iter().map(|s| s.1).sum();
    if segs.is_empty() || segs.len() > d.segs || len % SECTOR != 0 || sector + (len / SECTOR) as u64 > d.capacity {
        return Err(-EIO);
    }
    submit(k, if write { T_OUT } else { T_IN }, sector, segs, Span::new(sector, (len / SECTOR) as u64, write), sleep)
}

/// typ の要求を 1 つ出して終わるまで待つ (頭、segs の中身、答え)。flush は中身なし、捨てると 0 にするは範囲が中身。span は、
/// その要求が触るディスクのセクタ
fn submit(k: usize, typ: u32, sector: u64, segs: &[(*mut u8, usize)], span: Span, sleep: bool) -> Result<(), i64> {
    const EIO: i64 = 5;
    // 中身をデバイスが読む要求 (書く、捨てる、0 にする)
    let write = matches!(typ, T_OUT | T_DISCARD | T_WRITE_ZEROES);
    let t0 = crate::timer::uptime_ns();
    let reap = || complete(disk(k));
    let mut done: Option<()> = None;
    let done = &raw mut done;
    let tag = blkq::enter(|| &mut disk(k).bq, span, done, sleep, reap);
    let hdr = ReqHeader { typ, reserved: 0, sector };
    let mut status: u8 = 0xff;
    let d = disk(k);
    let indirect = d.tables.get(tag).copied();
    let mut put = |i: usize, v: Desc| match indirect {
        // SAFETY: 札の表は 1 ページ (256 こ) で、segs は 254 まで。前の要求は終わっていて、デバイスはもう見ない
        Some(t) => unsafe { t.add(i).write_volatile(v) },
        None => *d.q.desc(i) = v,
    };
    put(0, Desc { addr: v2p(&hdr as *const _ as usize) as u64, len: size_of::<ReqHeader>() as u32, flags: DESC_NEXT, next: 1 });
    for (i, &(buf, n)) in segs.iter().enumerate() {
        put(1 + i, Desc { addr: v2p(buf as usize) as u64, len: n as u32, flags: DESC_NEXT | if write { 0 } else { DESC_WRITE }, next: (2 + i) as u16 });
    }
    let end = 1 + segs.len();
    put(end, Desc { addr: v2p(&raw mut status as usize) as u64, len: 1, flags: DESC_WRITE, next: 0 });
    if let Some(t) = indirect {
        *d.q.desc(tag) = Desc { addr: v2p(t as usize) as u64, len: ((end + 1) * size_of::<Desc>()) as u32, flags: DESC_INDIRECT, next: 0 };
    }
    d.q.push(tag as u16);
    d.q.notify(&d.mmio);
    // 終わるまで待つ (印は complete がつける: 割り込み、タイマ、回っているほかの人、自分)
    blkq::wait(done, sleep, reap);
    let d = disk(k);
    if write {
        d.unflushed.wrote();
    }
    crate::smp::disk_wait(t0, sleep);
    if !sleep {
        d.mmio.ack();
    }
    if unsafe { (&raw const status).read_volatile() } != 0 {
        return Err(-EIO);
    }
    Ok(())
}

pub fn read(k: usize, sector: u64, buf: &mut [u8]) -> Result<(), i64> {
    rw(k, sector, buf.as_mut_ptr(), buf.len(), false, false)
}

/// 眠って待つ read (眠ってよいところだけ: 大きなロックはほかの CPU が使う。RefCell を借りたまま呼ばないこと)
pub fn read_wait(k: usize, sector: u64, buf: &mut [u8]) -> Result<(), i64> {
    rw(k, sector, buf.as_mut_ptr(), buf.len(), false, true)
}

pub fn write(k: usize, sector: u64, buf: &[u8]) -> Result<(), i64> {
    rw(k, sector, buf.as_ptr() as *mut u8, buf.len(), true, false)
}

/// 眠って待つ write (ext4 の、眠って書く書き出し: fsync や sync。buf は書き終わるまで呼ぶ側のもの)
pub fn write_wait(k: usize, sector: u64, buf: &[u8]) -> Result<(), i64> {
    rw(k, sector, buf.as_ptr() as *mut u8, buf.len(), true, true)
}

/// pages (each バイトずつ、max_segs こまで) へ、つづけて sector から読み書きする (写さずに)
pub fn rw_pages(k: usize, sector: u64, pages: &[*mut u8], each: usize, write: bool, sleep: bool) -> Result<(), i64> {
    let segs: alloc::vec::Vec<(*mut u8, usize)> = pages.iter().map(|&p| (p, each)).collect();
    rw_segs(k, sector, &segs, write, sleep)
}
