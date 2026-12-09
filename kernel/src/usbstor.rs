// USB のストレージ (Linux の drivers/usb/storage の usb-storage と、drivers/scsi の sd): Bulk-Only Transport
// (CBW を出し、中身を運び、CSW を受ける) で SCSI のコマンドを送るディスク。
//   つかむ     xhci.rs が数えた装置の、class 8 (Mass Storage)、subclass 6 (SCSI transparent)、protocol 0x50
//              (Bulk-Only) の口 (Linux の usb_stor_probe1: bulk の IN と OUT の端点)。Get Max LUN (しくじれば LUN
//              は 0 だけ)
//   数える     SCSI のホスト (hostN: Linux の scsi_host の番号。いちばん小さい空き) と LUN 0 の装置 (H:0:0:0)。
//              INQUIRY (種類 0 のディスクだけ)、TEST UNIT READY (UNIT ATTENTION のあいだはくり返す)、READ
//              CAPACITY(10) (足りなければ (16))、MODE SENSE(6) (書けないか) で、sd の名前 (sda から。いちばん小さい
//              空き) をつけ、block.rs の add_disk へ
//   読み書き   READ(10) と WRITE(10) を 1 回に max_sectors (240。SuperSpeed は 2048: Linux の device_configure)
//              まで。CSW が失敗なら REQUEST SENSE を読み (Linux の usb_stor_invoke_transport の auto-sense)、UNIT
//              ATTENTION なら出しなおす。端点が止まれば CLEAR_FEATURE (ENDPOINT_HALT) で、CSW がおかしければ
//              Bulk-Only Mass Storage Reset でもどす
// 転送は xhci.rs の submit (終わると done に。番号は usbfs と分けて 1 << 62 から)、待つのは sleep_nointr_until
// (Linux の SCSI の時間切れ 30 秒)。モジュール usb_storage (modprobe usb-storage)。/sys の SCSI の木と sdX は
// sysscsi.rs (slots と stor で読む)。あとからつないだ装置は usb-hub が数えたあと added で、外した装置は remove で
// (Linux の usb_stor_disconnect: ディスクを block.rs の del_disk で外す。開いているあいだはホストと sd の番号を
// とっておき、みな閉じたら release で空ける)。まだ: 512 バイトでないセクタ、LUN が 2 つ以上、UAS
use crate::block::{self, Gendisk, SECTOR};
use crate::cell::Bkl;
use crate::xhci::{self, Urb};
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

const EIO: i64 = 5;
const ENOMEM: i64 = 12;
const ENODEV: i64 = 19;
const EPIPE: i64 = 32;
const ETIMEDOUT: i64 = 110;

/// sd の major (Linux の SCSI_DISK0_MAJOR)。ディスクごとに 16 の minor (区画は 15 まで)
pub const SD_MAJOR: u32 = 8;
const PAGE: usize = crate::memlayout::PGSIZE;
/// 1 回のコマンドで運ぶセクタの上限 (Linux の usb_stor_host_template の max_sectors。SuperSpeed からは 2048:
/// usb-storage の device_configure)
const MAX_SECTORS: usize = 240;
const MAX_SECTORS_SS: usize = 2048;
/// コマンドの時間切れ (Linux の SD_TIMEOUT: 30 秒)
const TIMEOUT_MS: u64 = 30_000;

/// つかんだ口と、そのディスク
pub struct Stor {
    /// バスと装置 (xhci.rs の buses の番号)、口の番号
    pub b: u8,
    pub d: u8,
    pub iface: u8,
    /// bulk の IN と OUT の端点 (番地と descriptor の bmAttributes、wMaxPacketSize、bInterval)
    ep_in: (u8, (u8, u16, u8)),
    ep_out: (u8, (u8, u16, u8)),
    /// SCSI のホストの番号 (hostN)
    pub host: u32,
    /// CBW の tag (出すたびに 1 足す)
    tag: u32,
    /// INQUIRY の答え (36 バイト: 種類、取りはずせるか、版、vendor、model、rev)
    pub inquiry: [u8; 36],
    /// 論理ブロックの数と大きさ
    pub blocks: u64,
    pub bsize: u32,
    /// 書けないか (MODE SENSE の WP)
    pub ro: bool,
    /// sd の番号 (0 が sda) と block.rs のディスクの番号 (0 はまだ)
    pub index: u32,
    pub disk: u8,
    /// 1 回に運ぶセクタの上限
    pub max_sectors: usize,
    /// INQUIRY が読めたか (SCSI の装置 H:0:0:0 がある)
    pub sdev: bool,
    /// 書き出しのキャッシュがあるか (MODE SENSE の Caching のページの WCE) と FUA (DPOFUA)
    pub wce: bool,
    pub fua: bool,
    /// 出したコマンド、終わったコマンド、しくじったコマンドの数 (Linux の iorequest_cnt、iodone_cnt、ioerr_cnt)
    pub cnt: [u32; 3],
    /// 外した (ディスクを開いているものがあるあいだ、ホストと sd の番号をとっておく)
    pub gone: bool,
}

static STORS: Bkl<Vec<Option<Stor>>> = Bkl::new(Vec::new());
/// 終わった転送: (番号, 状態, 運んだ長さ)
static DONE: Bkl<Vec<(u64, i32, usize)>> = Bkl::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1 << 62);

fn chan() -> usize {
    &DONE as *const _ as usize
}

/// 転送が終わった (xhci.rs から)
pub fn done(id: u64, status: i32, actual: usize) {
    DONE.get().push((id, status, actual));
    crate::proc::wakeup(chan());
}

/// つかんだ口とディスク (外して、まだ番号をとっておくものも)
pub fn stors() -> impl Iterator<Item = &'static Stor> {
    STORS.get().iter().flatten()
}

/// つかんでいる口とディスク (番号つき: sysscsi.rs の /sys)
pub fn slots() -> impl Iterator<Item = (u8, &'static Stor)> {
    STORS.get().iter().enumerate().filter_map(|(k, s)| Some((k as u8, s.as_ref().filter(|s| !s.gone)?)))
}

pub fn stor(k: u8) -> Option<&'static Stor> {
    STORS.get().get(k as usize)?.as_ref().filter(|s| !s.gone)
}

/// その口を usb-storage がつかんでいるか (sysusb.rs の口のドライバ)
pub fn claimed(b: u8, d: u8, ifnum: u8) -> bool {
    slots().any(|(_, s)| (s.b, s.d, s.iface) == (b, d, ifnum))
}

/// 外した装置 (バス b の d 番目: xhci.rs の disconnect から。Linux の usb_stor_disconnect、scsi_remove_host と
/// sd_remove): ディスクを外し (block.rs の del_disk)、だれも開いていなければ番号も放す
pub fn remove(b: u8, d: u8) {
    let ks: Vec<usize> = slots().filter(|(_, s)| (s.b, s.d) == (b, d)).map(|(k, _)| k as usize).collect();
    for k in ks {
        let Some(s) = STORS.get()[k].as_mut() else { continue };
        s.gone = true;
        match s.disk {
            0 => STORS.get()[k] = None,
            disk => block::del_disk(disk),
        }
    }
}

/// 外したディスクをみな閉じた (block.rs の Gendisk の release): ホストと sd の番号を空ける
fn release(key: usize) {
    if let Some(s) = STORS.get().get_mut(key) {
        *s = None;
    }
}

/// モジュール usb_storage を読みこんだか
static ACTIVE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// あとからつないだ装置 (xhci.rs の usb-hub が数えたあと。Linux の usb_stor_probe1): mass storage の口ならつかむ
pub fn added(b: u8, d: u8) {
    if ACTIVE.load(Ordering::Relaxed) {
        attach(b, d);
    }
}

/// 転送を出して終わりを待つ (時間切れはとりやめて ETIMEDOUT)。状態と運んだ長さ
fn xfer(b: u8, d: u8, ep: u8, desc: (u8, u16, u8), setup: Option<[u8; 8]>, pages: &[*mut u8], len: usize) -> Result<(i32, usize), i64> {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let u = Urb { id, done, ep, desc, setup, len, zero: false };
    xhci::submit(b, d, &u, pages)?;
    let deadline = crate::timer::ticks() + (TIMEOUT_MS * crate::timer::HZ).div_ceil(1000);
    loop {
        xhci::kick();
        if let Some(k) = DONE.get().iter().position(|x| x.0 == id) {
            let (_, st, n) = DONE.get().remove(k);
            return Ok((st, n));
        }
        if crate::timer::ticks() >= deadline {
            xhci::cancel(id);
            DONE.get().retain(|x| x.0 != id);
            return Err(-ETIMEDOUT);
        }
        crate::proc::sleep_nointr_until(chan(), deadline);
    }
}

/// ページを len バイトぶん
fn alloc_pages(len: usize) -> Result<Vec<*mut u8>, i64> {
    let mut v = Vec::new();
    for _ in 0..len.div_ceil(PAGE).max(1) {
        match crate::kalloc::alloc() {
            Some(p) => v.push(p),
            None => {
                free_pages(&v);
                return Err(-ENOMEM);
            }
        }
    }
    Ok(v)
}

fn free_pages(v: &[*mut u8]) {
    for &p in v {
        crate::kalloc::free(p);
    }
}

/// 制御転送 (中身なし)
fn control(b: u8, d: u8, setup: [u8; 8]) -> Result<(), i64> {
    let (st, _) = xfer(b, d, 0, (0, 64, 0), Some(setup), &[], 0)?;
    if st < 0 { Err(st as i64) } else { Ok(()) }
}

/// 止まった端点をもどす (Linux の usb_stor_clear_halt: CLEAR_FEATURE (ENDPOINT_HALT) と端点のリセット)
fn clear_halt(b: u8, d: u8, ep: u8) {
    let _ = control(b, d, [0x02, 1, 0, 0, ep, 0, 0, 0]);
    xhci::reset_ep(b, d, ep);
}

/// SCSI のコマンドの終わり
enum Cmd {
    /// 運んだバイト数 (CSW の residue を引いたもの)
    Ok(usize),
    /// CHECK CONDITION (CSW の status 1)
    Check,
}

/// Bulk-Only でコマンドを 1 つ (Linux の usb_stor_Bulk_transport)。data は IN なら読んだものを入れ、OUT なら送る
fn bulk_cmd(k: usize, cdb: &[u8], input: bool, data: &mut [u8]) -> Result<Cmd, i64> {
    let s = STORS.get().get_mut(k).and_then(|s| s.as_mut()).ok_or(-ENODEV)?;
    let (b, d, iface, ein, eout) = (s.b, s.d, s.iface, s.ep_in, s.ep_out);
    s.tag = s.tag.wrapping_add(1);
    s.cnt[0] = s.cnt[0].wrapping_add(1);
    let tag = s.tag;
    let len = data.len();
    // CBW: 'USBC'、tag、長さ、向き、LUN、コマンドの長さとコマンド
    let page = alloc_pages(PAGE)?;
    let cbw = unsafe { core::slice::from_raw_parts_mut(page[0], 31) };
    cbw.fill(0);
    cbw[0..4].copy_from_slice(&0x4342_5355u32.to_le_bytes());
    cbw[4..8].copy_from_slice(&tag.to_le_bytes());
    cbw[8..12].copy_from_slice(&(len as u32).to_le_bytes());
    cbw[12] = if input && len > 0 { 0x80 } else { 0 };
    cbw[14] = cdb.len() as u8;
    cbw[15..15 + cdb.len()].copy_from_slice(cdb);
    let r = (|| {
        let (st, _) = xfer(b, d, eout.0, eout.1, None, &page, 31)?;
        if st < 0 {
            if st as i64 == -EPIPE {
                clear_halt(b, d, eout.0);
            }
            return Err(-EIO);
        }
        // 中身
        let mut moved = 0;
        if len > 0 {
            let pages = alloc_pages(len)?;
            if !input {
                for (i, &p) in pages.iter().enumerate() {
                    let n = (len - i * PAGE).min(PAGE);
                    unsafe { core::slice::from_raw_parts_mut(p, n) }.copy_from_slice(&data[i * PAGE..i * PAGE + n]);
                }
            }
            let ep = if input { ein } else { eout };
            let r = xfer(b, d, ep.0, ep.1, None, &pages, len);
            if let Ok((st, n)) = r {
                moved = n;
                if input {
                    for (i, &p) in pages.iter().enumerate().take(n.div_ceil(PAGE)) {
                        let m = (n - i * PAGE).min(PAGE);
                        data[i * PAGE..i * PAGE + m].copy_from_slice(unsafe { core::slice::from_raw_parts(p, m) });
                    }
                }
                // 止まった端点はもどして CSW を読む (Linux と同じ)
                if st as i64 == -EPIPE {
                    clear_halt(b, d, ep.0);
                } else if st < 0 {
                    free_pages(&pages);
                    return Err(-EIO);
                }
            }
            free_pages(&pages);
            r?;
        }
        // CSW: 'USBS'、tag、residue、status (止まっていたら、もどして 1 度だけ読みなおす)
        let mut csw = [0u8; 13];
        for retry in 0..2 {
            let (st, n) = xfer(b, d, ein.0, ein.1, None, &page, 13)?;
            if st as i64 == -EPIPE && retry == 0 {
                clear_halt(b, d, ein.0);
                continue;
            }
            if st < 0 || n != 13 {
                return Err(-EIO);
            }
            csw.copy_from_slice(unsafe { core::slice::from_raw_parts(page[0], 13) });
            break;
        }
        let sig = u32::from_le_bytes(csw[0..4].try_into().unwrap());
        let ctag = u32::from_le_bytes(csw[4..8].try_into().unwrap());
        let residue = u32::from_le_bytes(csw[8..12].try_into().unwrap()) as usize;
        if sig != 0x5342_5355 || ctag != tag || csw[12] > 1 {
            // おかしい CSW と phase error: Bulk-Only Mass Storage Reset と、両方の端点をもどす (Linux の
            // usb_stor_Bulk_reset)
            let _ = control(b, d, [0x21, 0xff, 0, 0, iface, 0, 0, 0]);
            clear_halt(b, d, ein.0);
            clear_halt(b, d, eout.0);
            return Err(-EIO);
        }
        if csw[12] == 1 {
            return Ok(Cmd::Check);
        }
        // 運んだ長さ (Linux は residue と運んだものの多いほうを残りとする)
        Ok(Cmd::Ok(moved.min(len.saturating_sub(residue))))
    })();
    free_pages(&page);
    if let Some(s) = STORS.get().get_mut(k).and_then(|s| s.as_mut()) {
        s.cnt[1] = s.cnt[1].wrapping_add(1);
        if !matches!(r, Ok(Cmd::Ok(_))) {
            s.cnt[2] = s.cnt[2].wrapping_add(1);
        }
    }
    r
}

/// コマンドと、CHECK CONDITION なら REQUEST SENSE (sense key, ASC, ASCQ)
fn scsi(k: usize, cdb: &[u8], input: bool, data: &mut [u8]) -> Result<Result<usize, (u8, u8, u8)>, i64> {
    match bulk_cmd(k, cdb, input, data)? {
        Cmd::Ok(n) => Ok(Ok(n)),
        Cmd::Check => {
            let mut sense = [0u8; 18];
            match bulk_cmd(k, &[0x03, 0, 0, 0, 18, 0], true, &mut sense)? {
                Cmd::Ok(_) => Ok(Err((sense[2] & 0xf, sense[12], sense[13]))),
                Cmd::Check => Err(-EIO),
            }
        }
    }
}

/// コマンドを、UNIT ATTENTION (6) のあいだは 3 回まで出しなおす (Linux の scsi_check_sense の NEEDS_RETRY)
fn scsi_retry(k: usize, cdb: &[u8], input: bool, data: &mut [u8]) -> Result<Result<usize, (u8, u8, u8)>, i64> {
    let mut r = scsi(k, cdb, input, data)?;
    for _ in 0..3 {
        match r {
            Err((6, _, _)) => r = scsi(k, cdb, input, data)?,
            _ => break,
        }
    }
    Ok(r)
}

/// READ(10) と WRITE(10) (ブロックは 512 バイト)
fn rw(k: usize, sector: u64, buf: &mut [u8], write: bool) -> Result<(), i64> {
    let total = buf.len() / SECTOR;
    let max = STORS.get().get(k).and_then(|s| s.as_ref()).map_or(MAX_SECTORS, |s| s.max_sectors);
    let mut at = 0;
    while at < total {
        let n = (total - at).min(max);
        let lba = sector + at as u64;
        if lba + n as u64 > u32::MAX as u64 {
            return Err(-EIO);
        }
        let op = if write { 0x2a } else { 0x28 };
        let l = (lba as u32).to_be_bytes();
        let c = (n as u16).to_be_bytes();
        let cdb = [op, 0, l[0], l[1], l[2], l[3], 0, c[0], c[1], 0];
        match scsi_retry(k, &cdb, !write, &mut buf[at * SECTOR..(at + n) * SECTOR])? {
            Ok(m) if m == n * SECTOR => at += n,
            _ => return Err(-EIO),
        }
    }
    Ok(())
}

/// block.rs から: ディスク (key は STORS の番号) の sector から読む
fn read(key: usize, sector: u64, buf: &mut [u8]) -> Result<(), i64> {
    rw(key, sector, buf, false)
}

fn write(key: usize, sector: u64, buf: &[u8]) -> Result<(), i64> {
    // WRITE は送るだけなので、写してから
    let mut v = buf.to_vec();
    rw(key, sector, &mut v, true)
}

/// mass storage の Bulk-Only の口: (口の番号, bulk IN, bulk OUT)
fn find_iface(cd: &[u8]) -> Option<(u8, (u8, (u8, u16, u8)), (u8, (u8, u16, u8)))> {
    let (mut o, mut cur, mut found) = (0, None, None);
    let (mut ein, mut eout) = (None, None);
    while o + 2 <= cd.len() && cd[o] >= 2 && o + cd[o] as usize <= cd.len() {
        let b = &cd[o..o + cd[o] as usize];
        o += b.len();
        if b[1] == 4 && b.len() >= 9 {
            if found.is_some() {
                break;
            }
            cur = (b[3] == 0 && b[5] == 8 && b[6] == 6 && b[7] == 0x50).then_some(b[2]);
            if cur.is_some() {
                found = cur;
            }
        } else if b[1] == 5 && b.len() >= 7 && cur.is_some() && b[3] & 3 == 2 {
            let e = (b[2], (b[3], u16::from_le_bytes([b[4], b[5]]), b[6]));
            let slot = if b[2] & 0x80 != 0 { &mut ein } else { &mut eout };
            slot.get_or_insert(e);
        }
    }
    Some((found?, ein?, eout?))
}

/// sd の名前 (Linux の sd_format_disk_name: a..z、aa..zz、aaa..)
pub fn sd_name(mut i: u32) -> String {
    let mut s = Vec::new();
    loop {
        s.push(b'a' + (i % 26) as u8);
        if i < 26 {
            break;
        }
        i = i / 26 - 1;
    }
    s.reverse();
    alloc::format!("sd{}", core::str::from_utf8(&s).unwrap_or(""))
}

/// 口をつかんでディスクを数える (Linux の storage_probe、usb_stor_scan_dwork、scsi_scan_host と sd_probe)
fn attach(b: u8, d: u8) {
    let Some(bu) = xhci::buses().get(b as usize) else { return };
    let Some(u) = bu.devs.get(d as usize).and_then(|u| u.as_ref()) else { return };
    let Some((iface, ep_in, ep_out)) = u.cds.first().and_then(|cd| find_iface(cd)) else { return };
    if claimed(b, d, iface) || crate::usbfs::claimed(b, d, iface) {
        return;
    }
    let used = |h: u32| stors().any(|s| s.host == h);
    let host = (0..).find(|&h| !used(h)).unwrap_or(0);
    let max_sectors = if u.speed >= 4 { MAX_SECTORS_SS } else { MAX_SECTORS };
    let st = Stor {
        b,
        d,
        iface,
        ep_in,
        ep_out,
        host,
        tag: 0,
        inquiry: [0; 36],
        blocks: 0,
        bsize: SECTOR as u32,
        ro: false,
        index: 0,
        disk: 0,
        max_sectors,
        sdev: false,
        wce: false,
        fua: false,
        cnt: [0; 3],
        gone: false,
    };
    let k = match STORS.get().iter().position(Option::is_none) {
        Some(k) => {
            STORS.get()[k] = Some(st);
            k
        }
        None => {
            STORS.get().push(Some(st));
            STORS.get().len() - 1
        }
    };
    println!("scsi host{}: usb-storage {}-{}:1.{}", host, bu.num, u.port, iface);
    // Get Max LUN (LUN 0 だけを見る。口は上でつかんだので、usb-hub と modprobe の両方からは来ない)
    if let Ok(page) = alloc_pages(PAGE) {
        let _ = xfer(b, d, 0, (0, 64, 0), Some([0xa1, 0xfe, 0, 0, iface, 0, 1, 0]), &page, 1);
        free_pages(&page);
    }
    if let Err(e) = probe(k) {
        println!("usb-storage: host{}: no disk ({})", host, e);
    }
}

/// LUN 0 を見て、ディスクなら sd を作る
fn probe(k: usize) -> Result<(), i64> {
    let mut inq = [0u8; 36];
    match scsi_retry(k, &[0x12, 0, 0, 0, 36, 0], true, &mut inq)? {
        Ok(n) if n >= 5 => {}
        _ => return Err(-EIO),
    }
    let s = STORS.get()[k].as_mut().ok_or(-ENODEV)?;
    s.inquiry = inq;
    s.sdev = true;
    if inq[0] & 0x1f != 0 {
        return Err(-ENODEV);
    }
    // 用意ができるまで (UNIT ATTENTION と NOT READY を 5 回まで)
    for _ in 0..5 {
        if let Ok(Ok(_)) = scsi(k, &[0, 0, 0, 0, 0, 0], false, &mut []) {
            break;
        }
    }
    let mut cap = [0u8; 8];
    let (mut blocks, mut bsize) = match scsi_retry(k, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], true, &mut cap)? {
        Ok(8) => (u32::from_be_bytes(cap[0..4].try_into().unwrap()) as u64 + 1, u32::from_be_bytes(cap[4..8].try_into().unwrap())),
        _ => return Err(-EIO),
    };
    if blocks == 1 << 32 {
        // READ CAPACITY(16) (SERVICE ACTION IN 0x10)
        let mut c16 = [0u8; 32];
        if let Ok(Ok(n)) = scsi_retry(k, &[0x9e, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 0, 0], true, &mut c16)
            && n >= 12
        {
            blocks = u64::from_be_bytes(c16[0..8].try_into().unwrap()) + 1;
            bsize = u32::from_be_bytes(c16[8..12].try_into().unwrap());
        }
    }
    // 書けないか (MODE SENSE(6) の device-specific parameter の WP)、書き出しのキャッシュと FUA (Linux の
    // sd_read_write_protect_flag と sd_read_cache_type: usb-storage は skip_ms_page_8 なので、ページ 0x3f を 192
    // バイトで読んで Caching のページ 8 を探す。なければ write through)
    let mut ms = [0u8; 192];
    let (mut ro, mut wce, mut fua) = (false, false, false);
    if let Ok(n) = scsi_retry(k, &[0x1a, 0, 0x3f, 0, 192, 0], true, &mut ms)?
        && n >= 4
    {
        ro = ms[2] & 0x80 != 0;
        let mut o = 4 + ms[3] as usize;
        while o + 2 < n {
            if ms[o] & 0x3f == 8 {
                (wce, fua) = (ms[o + 2] & 0x04 != 0 && !ro, ms[2] & 0x10 != 0);
                break;
            }
            o += 2 + ms[o + 1] as usize;
        }
    }
    if bsize as usize != SECTOR {
        println!("usb-storage: host{}: {} byte sectors (not yet)", STORS.get()[k].as_ref().map_or(0, |s| s.host), bsize);
        return Err(-EIO);
    }
    let used = |i: u32| stors().any(|s| s.disk != 0 && s.index == i);
    let index = (0..).find(|&i| !used(i)).unwrap_or(0);
    let s = STORS.get()[k].as_mut().ok_or(-ENODEV)?;
    (s.blocks, s.bsize, s.ro, s.index, s.wce, s.fua) = (blocks, bsize, ro, index, wce, fua);
    let name = sd_name(index);
    // 先読み (Linux の blk_apply_bdi_limits: 回るディスクで io_opt がなければ max_sectors の 2 倍、128 KiB より小さくは
    // しない)
    let ra_kb = (s.max_sectors as u32).max(128);
    let g = Gendisk {
        name: name.clone(),
        major: SD_MAJOR,
        first_minor: index * 16,
        ro,
        parts: Vec::new(),
        key: k,
        read,
        write,
        io: Vec::new(),
        ra_kb,
        seq: 0,
        uuids: Vec::new(),
        dead: false,
        opens: 0,
        release,
    };
    let disk = block::add_disk(g, blocks);
    if let Some(s) = STORS.get()[k].as_mut() {
        s.disk = disk;
    }
    println!("sd {}:0:0:0: [{}] {} 512-byte logical blocks{}", STORS.get()[k].as_ref().map_or(0, |s| s.host), name, blocks, if ro { " (ro)" } else { "" });
    Ok(())
}

/// モジュール usb_storage: xHCI を起こし (まだなら)、mass storage の口をつかむ。xHCI があれば true (装置がなくても
/// ドライバはいる: Linux の usb_register)
pub fn init() -> bool {
    if !xhci::init() {
        return false;
    }
    crate::file::register_blkdev(SD_MAJOR, |mi, fl| {
        block::part_of_dev(SD_MAJOR, mi).map(|p| Ok(crate::file::Kind::Ops(alloc::rc::Rc::new(block::BlockFile::new(p, fl)))))
    });
    ACTIVE.store(true, Ordering::Relaxed);
    let mut list = Vec::new();
    for (b, bu) in xhci::buses().iter().enumerate() {
        for (d, u) in bu.devs.iter().enumerate() {
            if u.as_ref().is_some_and(|u| u.port != 0) {
                list.push((b as u8, d as u8));
            }
        }
    }
    for (b, d) in list {
        attach(b, d);
    }
    true
}
