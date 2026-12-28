// loop 装置 (Linux の drivers/block/loop.c): ファイル (かブロック装置) をブロック装置に見せる。
// - /dev/loop-control (10, 237): LOOP_CTL_ADD (番号の装置を作る。あれば EEXIST、負なら空いたいちばん小さい番号)、
//   LOOP_CTL_REMOVE (つないでいて開いている人がいれば EBUSY、なければ ENODEV、負は EINVAL)、LOOP_CTL_GET_FREE
//   (つないでいないいちばん小さい番号。なければ作る)。ほかは ENOSYS
// - /dev/loopN (7, N。起動のときに 0〜7: Linux の BLK_DEV_LOOP_MIN_COUNT): LOOP_SET_FD と LOOP_CONFIGURE でファイルに
//   つなぎ (block_size と flags と loop_info64 も)、LOOP_CLR_FD で外す (印をつけ、最後に閉じたときに外す。1 人だけなら
//   すぐ開けなくなる)、LOOP_SET_STATUS64 / GET_STATUS64 (と古い形の LOOP_SET_STATUS / GET_STATUS)、LOOP_SET_CAPACITY
//   (ファイルの大きさを読みなおす)、LOOP_SET_BLOCK_SIZE、LOOP_SET_DIRECT_IO (0 だけ)、LOOP_CHANGE_FD は EOPNOTSUPP、
//   知らないものは EINVAL。BLKGETSIZE64 / BLKGETSIZE / BLKSSZGET / BLKBSZGET / BLKROGET
// - 読み書きは、つないだファイルの offset から (Linux の lo_rw_aio)。大きさは (ファイルの大きさ - offset、sizelimit
//   まで) をセクタ (512) に切り下げたもので、つないだとき、SET_STATUS で offset か sizelimit が変わったとき、
//   SET_CAPACITY で決める。終わりから先は読むと 0、書くと ENOSPC、またぐものは短く。ファイルの終わりより先は 0。
//   読むだけ (LO_FLAGS_READ_ONLY: つないだファイルか loop の口が書けない) に書くと EPERM、外している途中は EIO
// - LO_FLAGS_AUTOCLEAR なら最後に閉じたときに外す
// aios のちがい: ブロック装置のページキャッシュがない (読み書きはそのままファイルへ。Linux は loop の読み書きを
// キャッシュに持ち、fsync まで元のファイルに書かない)。区画を読まない (PARTSCAN は印だけ)。DIRECT_IO はない (0 だけ
// 受ける)。/sys/block/loopN はない
use crate::cell::{Bkl, RefCell};
use crate::file::{self, FileOps, FileRef, Kind};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;

pub const MAJOR: u32 = 7;
const CTL_MINOR: u32 = 237;
/// 起動のときに作る数 (Linux の CONFIG_BLK_DEV_LOOP_MIN_COUNT)
const MIN_COUNT: u32 = 8;
/// minor は 20 ビット (Linux の MINORBITS)
const MAX_NUM: i64 = 1 << 20;

const LO_FLAGS_READ_ONLY: u32 = 1;
const LO_FLAGS_AUTOCLEAR: u32 = 4;
const LO_FLAGS_PARTSCAN: u32 = 8;
const LO_FLAGS_DIRECT_IO: u32 = 16;
const SET_STATUS_SETTABLE: u32 = LO_FLAGS_AUTOCLEAR | LO_FLAGS_PARTSCAN;
const SET_STATUS_CLEARABLE: u32 = LO_FLAGS_AUTOCLEAR;
const CONFIGURE_SETTABLE: u32 = LO_FLAGS_READ_ONLY | LO_FLAGS_AUTOCLEAR | LO_FLAGS_PARTSCAN | LO_FLAGS_DIRECT_IO;
const LO_NAME_SIZE: usize = 64;
const LO_KEY_SIZE: u32 = 32;
const SECTOR: u64 = 512;

const LOOP_SET_FD: u64 = 0x4C00;
const LOOP_CLR_FD: u64 = 0x4C01;
const LOOP_SET_STATUS: u64 = 0x4C02;
const LOOP_GET_STATUS: u64 = 0x4C03;
const LOOP_SET_STATUS64: u64 = 0x4C04;
const LOOP_GET_STATUS64: u64 = 0x4C05;
const LOOP_CHANGE_FD: u64 = 0x4C06;
const LOOP_SET_CAPACITY: u64 = 0x4C07;
const LOOP_SET_DIRECT_IO: u64 = 0x4C08;
const LOOP_SET_BLOCK_SIZE: u64 = 0x4C09;
const LOOP_CONFIGURE: u64 = 0x4C0A;
const LOOP_CTL_ADD: u64 = 0x4C80;
const LOOP_CTL_REMOVE: u64 = 0x4C81;
const LOOP_CTL_GET_FREE: u64 = 0x4C82;

const EPERM: i64 = 1;
const EIO: i64 = 5;
const ENXIO: i64 = 6;
const EBADF: i64 = 9;
const EFAULT: i64 = 14;
const EBUSY: i64 = 16;
const EEXIST: i64 = 17;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const ENOTTY: i64 = 25;
const ENOSPC: i64 = 28;
const ENOSYS: i64 = 38;
const EOVERFLOW: i64 = 75;
const EOPNOTSUPP: i64 = 95;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Unbound,
    Bound,
    /// 外している途中 (LOOP_CLR_FD を 1 人だけが開いているときか、AUTOCLEAR の最後の close): 開けない、読み書きは EIO
    Rundown,
}

struct Dev {
    num: u32,
    state: State,
    /// つないだファイル (Linux の lo_backing_file)
    file: Option<FileRef>,
    offset: u64,
    sizelimit: u64,
    flags: u32,
    name: [u8; LO_NAME_SIZE],
    /// 大きさ (バイト。セクタに切り下げたもの: Linux の set_capacity)
    size: u64,
    /// 論理ブロックの大きさ (BLKSSZGET)
    bsize: u32,
    /// 開いている口の数 (Linux の disk_openers)
    openers: usize,
    /// ひとりじめしている口がある (O_EXCL とマウント。Linux の bd_holder)
    held: bool,
}

impl Dev {
    fn new(num: u32) -> Dev {
        Dev { num, state: State::Unbound, file: None, offset: 0, sizelimit: 0, flags: 0, name: [0; LO_NAME_SIZE], size: 0, bsize: SECTOR as u32, openers: 0, held: false }
    }
}

static DEVS: Bkl<BTreeMap<u32, Rc<RefCell<Dev>>>> = Bkl::new(BTreeMap::new());

/// つないでいるファイルをみな f に (file::each_kept: そのマウントは、外すまで umount できない)
pub fn each_kept(f: &mut dyn FnMut(&FileRef)) {
    DEVS.get().values().filter_map(|d| d.try_borrow().ok()?.file.clone()).for_each(|x| f(&x));
}

fn dev(num: u32) -> Option<Rc<RefCell<Dev>>> {
    DEVS.get().get(&num).cloned()
}

/// 装置を作る (Linux の loop_add)。num が負なら空いたいちばん小さい番号。答えは番号
fn add(num: i64) -> Result<u32, i64> {
    let devs = DEVS.get();
    let n = if num >= 0 {
        if num >= MAX_NUM {
            return Err(-EINVAL);
        }
        if devs.contains_key(&(num as u32)) {
            return Err(-EEXIST);
        }
        num as u32
    } else {
        (0..).find(|n| !devs.contains_key(n)).unwrap()
    };
    devs.insert(n, Rc::new(RefCell::new(Dev::new(n))));
    // devtmpfs のノード (udev の規則では disk のグループの 0660)
    crate::fs::add_dev(&format!("loop{}", n), 0o660, true, MAJOR, n);
    Ok(n)
}

/// 起動のとき: /dev/loop-control と /dev/loop0〜7
pub fn init() {
    file::register_blkdev(MAJOR, open);
    file::register_misc(CTL_MINOR, |_| Ok(Kind::Ops(Rc::new(Control))));
    crate::fs::add_dev("loop-control", 0o660, false, 10, CTL_MINOR);
    for i in 0..MIN_COUNT {
        let _ = add(i as i64);
    }
}

/// /dev/loopN を開く (Linux の lo_open: 外している途中なら ENXIO。O_EXCL は、だれかがひとりじめしていれば EBUSY)
fn open(minor: u32, flags: u32) -> Option<Result<Kind, i64>> {
    let d = dev(minor)?;
    if d.borrow().state == State::Rundown {
        return Some(Err(-ENXIO));
    }
    let hold = flags & file::O_EXCL != 0;
    if hold && core::mem::replace(&mut d.borrow_mut().held, true) {
        return Some(Err(-EBUSY));
    }
    d.borrow_mut().openers += 1;
    Some(Ok(Kind::Ops(Rc::new(LoopFile { dev: d, write: flags & file::O_ACCMODE != file::O_RDONLY, hold }))))
}

/// /dev/loop-control
struct Control;

impl FileOps for Control {
    fn describe(&self) -> String {
        "/dev/loop-control".into()
    }
    fn class(&self) -> usize {
        7
    }
    fn opened(&self) -> bool {
        true
    }
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        let num = arg as i32 as i64;
        Some(match req {
            LOOP_CTL_ADD => add(num).map(|n| n as i64),
            LOOP_CTL_REMOVE => remove(num).map(|_| 0),
            LOOP_CTL_GET_FREE => {
                let free = DEVS.get().iter().find(|(_, d)| d.borrow().state == State::Unbound).map(|(&n, _)| n);
                match free {
                    Some(n) => Ok(n as i64),
                    None => add(-1).map(|n| n as i64),
                }
            }
            _ => Err(-ENOSYS),
        })
    }
}

/// LOOP_CTL_REMOVE (Linux の loop_control_remove)
fn remove(num: i64) -> Result<(), i64> {
    if num < 0 {
        return Err(-EINVAL);
    }
    let d = u32::try_from(num).ok().and_then(dev).ok_or(-ENODEV)?;
    {
        let d = d.borrow();
        if d.state != State::Unbound || d.openers > 0 {
            return Err(-EBUSY);
        }
    }
    DEVS.get().remove(&(num as u32));
    crate::fs::remove_dev(&format!("loop{}", num), true, MAJOR, num as u32);
    Ok(())
}

/// 開いた /dev/loopN
pub struct LoopFile {
    dev: Rc<RefCell<Dev>>,
    /// 書く口 (Linux の BLK_OPEN_WRITE)
    write: bool,
    /// ひとりじめしている口
    hold: bool,
}

/// つないだファイルの大きさ (Linux の lo_calculate_size: offset を引き、sizelimit まで、セクタに切り下げ)
fn calc_size(d: &Dev, f: &FileRef) -> u64 {
    let total = backing_size(f);
    let mut n = total.saturating_sub(d.offset);
    if d.sizelimit > 0 && d.sizelimit < n {
        n = d.sizelimit;
    }
    n / SECTOR * SECTOR
}

fn backing_size(f: &FileRef) -> u64 {
    match &f.borrow().kind {
        Kind::Inode(i, _) => i.meta().size,
        Kind::Ops(o) => o.size().unwrap_or(0).max(0) as u64,
        _ => 0,
    }
}

/// ブロック装置 (loop か区画)
fn is_blockdev(k: &Kind) -> bool {
    matches!(k, Kind::Ops(o) if o.bdev().is_some())
}

/// つないだファイルを pos から読む (ファイルの終わりより先は 0)
fn backing_read(f: &FileRef, pos: usize, dst: &mut [u8]) -> Result<(), i64> {
    let ino = match &f.borrow().kind {
        Kind::Inode(i, _) => Some(i.clone()),
        _ => None,
    };
    let mut done = 0;
    while done < dst.len() {
        let n = match &ino {
            Some(i) => file::read_sleepable(i, pos + done, &mut dst[done..])?,
            None => file::pread_dev(f, pos + done, &mut dst[done..])?,
        };
        if n == 0 {
            dst[done..].fill(0);
            break;
        }
        done += n;
    }
    Ok(())
}

fn backing_write(f: &FileRef, pos: usize, src: &[u8]) -> Result<(), i64> {
    let ino = match &f.borrow().kind {
        Kind::Inode(i, _) => Some(i.clone()),
        _ => None,
    };
    let mut done = 0;
    while done < src.len() {
        let n = match &ino {
            Some(i) => i.write_at(pos + done, &src[done..])?,
            None => file::pwrite_dev(f, pos + done, &src[done..])?,
        };
        if n == 0 {
            return Err(-EIO);
        }
        done += n;
    }
    Ok(())
}

/// loop_info64 (232 バイト)
fn info64(d: &Dev) -> Result<[u8; 232], i64> {
    let f = d.file.clone().ok_or(-ENXIO)?;
    let st = crate::file::stat(&f);
    let mut b = [0u8; 232];
    b[0..8].copy_from_slice(&st.dev.to_le_bytes());
    b[8..16].copy_from_slice(&st.ino.to_le_bytes());
    b[16..24].copy_from_slice(&st.rdev.to_le_bytes());
    b[24..32].copy_from_slice(&d.offset.to_le_bytes());
    b[32..40].copy_from_slice(&d.sizelimit.to_le_bytes());
    b[40..44].copy_from_slice(&d.num.to_le_bytes());
    b[52..56].copy_from_slice(&d.flags.to_le_bytes());
    b[56..120].copy_from_slice(&d.name);
    Ok(b)
}

/// loop_info64 から (Linux の loop_set_status_from_info: 鍵の長さ、暗号は NONE だけ、offset と sizelimit のあふれ)
struct Info {
    offset: u64,
    sizelimit: u64,
    flags: u32,
    name: [u8; LO_NAME_SIZE],
}

fn parse_info64(b: &[u8]) -> Result<Info, i64> {
    let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    if u32_at(48) > LO_KEY_SIZE || u32_at(44) != 0 {
        return Err(-EINVAL);
    }
    let (offset, sizelimit) = (u64_at(24), u64_at(32));
    if offset > i64::MAX as u64 || sizelimit > i64::MAX as u64 {
        return Err(-EOVERFLOW);
    }
    let mut name = [0u8; LO_NAME_SIZE];
    name.copy_from_slice(&b[56..120]);
    name[LO_NAME_SIZE - 1] = 0;
    Ok(Info { offset, sizelimit, flags: u32_at(52), name })
}

/// 古い struct loop_info (arm64 で 160 バイト: lo_number 0、lo_device 4 (u32)、lo_inode 8、lo_rdevice 16 (u32)、
/// lo_offset 20 (int)、encrypt_type 24、encrypt_key_size 28、lo_flags 32、lo_name[64] 36、key[32] 100、lo_init[2] 136、
/// reserved 152) から loop_info64 の形へ (Linux の loop_info64_from_old)
const OLD_SIZE: usize = 160;

fn info64_from_old(o: &[u8]) -> [u8; 232] {
    let mut b = [0u8; 232];
    b[24..32].copy_from_slice(&(i32::from_le_bytes(o[20..24].try_into().unwrap()) as i64 as u64).to_le_bytes());
    b[44..48].copy_from_slice(&o[24..28]);
    b[48..52].copy_from_slice(&o[28..32]);
    b[52..56].copy_from_slice(&o[32..36]);
    b[56..120].copy_from_slice(&o[36..100]);
    b
}

/// loop_info64 から古い形へ (Linux の loop_info64_to_old: 切れたら EOVERFLOW)
fn info64_to_old(b: &[u8; 232]) -> Result<[u8; OLD_SIZE], i64> {
    let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let mut o = [0u8; OLD_SIZE];
    o[0..4].copy_from_slice(&b[40..44]);
    // lo_device と lo_rdevice は __kernel_old_dev_t (arm64 は u32)、lo_inode は unsigned long
    let (dev, ino, rdev, off) = (u64_at(0), u64_at(8), u64_at(16), u64_at(24));
    if dev > u32::MAX as u64 || rdev > u32::MAX as u64 || off > i32::MAX as u64 {
        return Err(-EOVERFLOW);
    }
    o[4..8].copy_from_slice(&(dev as u32).to_le_bytes());
    o[8..16].copy_from_slice(&ino.to_le_bytes());
    o[16..20].copy_from_slice(&(rdev as u32).to_le_bytes());
    o[20..24].copy_from_slice(&(off as i32).to_le_bytes());
    o[32..36].copy_from_slice(&b[52..56]);
    o[36..100].copy_from_slice(&b[56..120]);
    Ok(o)
}

fn copy_in(arg: usize, b: &mut [u8]) -> Result<(), i64> {
    crate::proc::current().pt().copy_in(b, arg).ok_or(-EFAULT)
}

fn copy_out(arg: usize, b: &[u8]) -> Result<i64, i64> {
    crate::proc::current().pt().copy_out(arg, b).ok_or(-EFAULT).map(|_| 0)
}

/// ブロックの大きさ: 512 からページ (4096) までの 2 のべき (Linux の blk_validate_block_size。ページより大きいものは、
/// 手本の Linux の loop では EINVAL)
fn valid_bsize(bs: u64) -> bool {
    (512..=4096).contains(&bs) && bs.is_power_of_two()
}

impl LoopFile {
    /// LOOP_SET_FD と LOOP_CONFIGURE (Linux の loop_configure)
    fn configure(&self, fd: u32, bsize: u32, info: Option<&[u8]>) -> Result<i64, i64> {
        let f = crate::sysfile::file_of(fd as i32 as i64 as u64).map_err(|_| -EBADF)?;
        {
            let fb = f.borrow();
            if fb.flags & file::O_PATH != 0 {
                return Err(-EBADF);
            }
            // 読めないもの (ディレクトリ) は EINVAL (Linux の loop_check_backing_file: read_iter がない)
            if let Kind::Inode(i, _) = &fb.kind
                && i.meta().is_dir()
            {
                return Err(-EINVAL);
            }
        }
        if self.dev.borrow().state != State::Unbound {
            return Err(-EBUSY);
        }
        // Linux の loop_validate_file: loop を下に重ねるなら、たどって自分 (EBADF) やつないでいない loop (EINVAL) でないこと。
        // 下はふつうのファイルかブロック装置
        let me = self.dev.borrow().num;
        let mut cur = f.clone();
        loop {
            let next = {
                let k = &cur.borrow().kind;
                match k.ops_ref::<LoopFile>() {
                    Some(l) => {
                        let d = l.dev.borrow();
                        if d.num == me {
                            return Err(-EBADF);
                        }
                        if d.state != State::Bound {
                            return Err(-EINVAL);
                        }
                        d.file.clone()
                    }
                    None => {
                        let ok = match k {
                            Kind::Inode(i, _) => i.meta().mode & crate::vfs::S_IFMT == crate::vfs::S_IFREG,
                            k => is_blockdev(k),
                        };
                        if !ok {
                            return Err(-EINVAL);
                        }
                        None
                    }
                }
            };
            match next {
                Some(n) => cur = n,
                None => break,
            }
        }
        let info = match info {
            Some(b) => parse_info64(b)?,
            None => Info { offset: 0, sizelimit: 0, flags: 0, name: [0; LO_NAME_SIZE] },
        };
        if info.flags & !CONFIGURE_SETTABLE != 0 {
            return Err(-EINVAL);
        }
        let bs = if bsize == 0 { SECTOR as u32 } else { bsize };
        if !valid_bsize(bs as u64) {
            return Err(-EINVAL);
        }
        let backing_write = f.borrow().flags & file::O_ACCMODE != file::O_RDONLY;
        let mut d = self.dev.borrow_mut();
        d.offset = info.offset;
        d.sizelimit = info.sizelimit;
        d.name = info.name;
        // aios は DIRECT_IO を持たない (Linux の loop_update_dio: 使えなければ落とす)
        d.flags = info.flags & !LO_FLAGS_DIRECT_IO;
        if !backing_write || !self.write {
            d.flags |= LO_FLAGS_READ_ONLY;
        }
        d.bsize = bs;
        d.size = calc_size(&d, &f);
        d.file = Some(f);
        d.state = State::Bound;
        Ok(0)
    }

    /// LOOP_SET_STATUS64 (Linux の loop_set_status)
    fn set_status(&self, b: &[u8]) -> Result<i64, i64> {
        if self.dev.borrow().state != State::Bound {
            return Err(-ENXIO);
        }
        let info = parse_info64(b)?;
        let mut d = self.dev.borrow_mut();
        let changed = d.offset != info.offset || d.sizelimit != info.sizelimit;
        d.offset = info.offset;
        d.sizelimit = info.sizelimit;
        d.name = info.name;
        d.flags &= !SET_STATUS_CLEARABLE;
        d.flags |= info.flags & SET_STATUS_SETTABLE;
        if changed && let Some(f) = d.file.clone() {
            d.size = calc_size(&d, &f);
        }
        Ok(0)
    }

    /// 書く口か CAP_SYS_ADMIN (Linux の lo_ioctl の SET_STATUS などの許し)
    fn may_change(&self) -> Result<(), i64> {
        if self.write || crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN) { Ok(()) } else { Err(-EPERM) }
    }

    fn loop_ioctl(&self, req: u64, arg: usize) -> Result<i64, i64> {
        match req {
            LOOP_SET_FD => self.configure(arg as u32, 0, None),
            LOOP_CONFIGURE => {
                // struct loop_config: fd、block_size、loop_info64、__reserved[8] (304 バイト)
                let mut c = [0u8; 304];
                copy_in(arg, &mut c)?;
                let fd = u32::from_le_bytes(c[0..4].try_into().unwrap());
                let bs = u32::from_le_bytes(c[4..8].try_into().unwrap());
                self.configure(fd, bs, Some(&c[8..240]))
            }
            LOOP_CHANGE_FD => Err(-EOPNOTSUPP),
            LOOP_CLR_FD => {
                // 印をつけ、1 人だけなら外している途中に (最後に閉じたときに外す: Linux の loop_clr_fd)
                let mut d = self.dev.borrow_mut();
                if d.state != State::Bound {
                    return Err(-ENXIO);
                }
                d.flags |= LO_FLAGS_AUTOCLEAR;
                if d.openers == 1 {
                    d.state = State::Rundown;
                }
                Ok(0)
            }
            LOOP_SET_STATUS | LOOP_SET_STATUS64 => {
                self.may_change()?;
                let b = if req == LOOP_SET_STATUS {
                    let mut o = [0u8; OLD_SIZE];
                    copy_in(arg, &mut o)?;
                    info64_from_old(&o)
                } else {
                    let mut b = [0u8; 232];
                    copy_in(arg, &mut b)?;
                    b
                };
                self.set_status(&b)
            }
            LOOP_GET_STATUS | LOOP_GET_STATUS64 => {
                if arg == 0 {
                    return Err(-EINVAL);
                }
                let b = {
                    let d = self.dev.borrow();
                    if d.state != State::Bound {
                        return Err(-ENXIO);
                    }
                    info64(&d)?
                };
                if req == LOOP_GET_STATUS { copy_out(arg, &info64_to_old(&b)?) } else { copy_out(arg, &b) }
            }
            LOOP_SET_BLOCK_SIZE => {
                self.may_change()?;
                let mut d = self.dev.borrow_mut();
                if d.state != State::Bound {
                    return Err(-ENXIO);
                }
                if d.bsize as u64 == arg as u64 {
                    return Ok(0);
                }
                if !valid_bsize(arg as u64) {
                    return Err(-EINVAL);
                }
                d.bsize = arg as u32;
                Ok(0)
            }
            LOOP_SET_CAPACITY | LOOP_SET_DIRECT_IO => {
                self.may_change()?;
                let mut d = self.dev.borrow_mut();
                if d.state != State::Bound {
                    return Err(-ENXIO);
                }
                if req == LOOP_SET_DIRECT_IO {
                    // 使っていなければ 0 は何もしない。使うのはできない (aios は DIRECT_IO を持たない: Linux の
                    // lo_can_use_dio が false のとき)
                    return if arg == 0 { Ok(0) } else { Err(-EINVAL) };
                }
                let f = d.file.clone().ok_or(-ENXIO)?;
                d.size = calc_size(&d, &f);
                Ok(0)
            }
            _ => Err(-EINVAL),
        }
    }
}

impl FileOps for LoopFile {
    fn describe(&self) -> String {
        format!("/dev/loop{}", self.dev.borrow().num)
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
    fn lockable(&self) -> bool {
        true
    }
    fn pollable(&self) -> bool {
        false
    }
    fn poll_mask(&self) -> Option<u32> {
        Some(file::POLLIN | file::POLLOUT | file::POLLRDNORM | file::POLLWRNORM)
    }
    fn poll_keys(&self) -> Option<alloc::vec::Vec<usize>> {
        Some(alloc::vec![])
    }
    /// 終わりから先は 0、外している途中は EIO (Linux の loop_queue_rq の BLK_STS_IOERR)
    fn read_at(&self, pos: usize, dst: &mut [u8]) -> Result<usize, i64> {
        let (f, off, size) = {
            let d = self.dev.borrow();
            if d.state == State::Rundown {
                return Err(-EIO);
            }
            (d.file.clone(), d.offset, d.size)
        };
        let n = dst.len().min((size as usize).saturating_sub(pos));
        if n == 0 {
            return Ok(0);
        }
        backing_read(&f.ok_or(-EIO)?, off as usize + pos, &mut dst[..n])?;
        Ok(n)
    }
    /// 読むだけなら EPERM、終わりからは ENOSPC、またぐものは短く (Linux の blkdev_write_iter)
    fn write_at(&self, pos: usize, src: &[u8]) -> Result<usize, i64> {
        let (f, off, size) = {
            let d = self.dev.borrow();
            if d.flags & LO_FLAGS_READ_ONLY != 0 {
                return Err(-EPERM);
            }
            if src.is_empty() {
                return Ok(0);
            }
            if pos as u64 >= d.size {
                return Err(-ENOSPC);
            }
            if d.state == State::Rundown {
                return Err(-EIO);
            }
            (d.file.clone(), d.offset, d.size)
        };
        let n = src.len().min(size as usize - pos);
        backing_write(&f.ok_or(-EIO)?, off as usize + pos, &src[..n])?;
        Ok(n)
    }
    fn size(&self) -> Option<i64> {
        Some(self.dev.borrow().size as i64)
    }
    /// もとのファイルだけを (Linux の lo_req_flush の vfs_fsync)。ほかのファイルシステムも書き出すと、この loop の上のものの書き出しの中から、
    /// それをもう 1 度書き出すことになる
    fn fsync(&self) -> Result<(), i64> {
        let Some(f) = self.dev.borrow().file.clone() else { return Ok(()) };
        // (ディスクを待って眠るので、口は借りずに)
        if let Some(o) = crate::sysfile::ops_of(&f) {
            return o.fsync();
        }
        let Some(i) = f.borrow().node().map(|(i, _)| i.clone()) else { return Ok(()) };
        if crate::proc::awake_on() {
            return i.sync_this(false);
        }
        crate::vfs::sync_one_wait(&i, Some(false))
    }
    fn bdev(&self) -> Option<(bool, u32)> {
        let d = self.dev.borrow();
        Some((d.flags & LO_FLAGS_READ_ONLY != 0, d.bsize))
    }
    fn under(&self) -> Option<(u32, u32)> {
        let f = self.dev.borrow().file.clone()?;
        match &f.borrow().kind {
            Kind::Inode(i, _) => Some(crate::vfs::fs_dev(i.id().0)),
            Kind::Ops(o) => Some(crate::vfs::decode_dev(o.stat().rdev)),
            _ => None,
        }
    }
    fn stat(&self) -> file::Stat {
        file::Stat::dev(crate::vfs::S_IFBLK | 0o660, crate::vfs::encode_dev((MAJOR, self.dev.borrow().num)))
    }
    fn mount(&self) -> (u64, bool) {
        file::dev_mount(&self.describe())
    }
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        const BLKROGET: u64 = 0x125E;
        const BLKGETSIZE: u64 = 0x1260;
        const BLKFLSBUF: u64 = 0x1261;
        const BLKSSZGET: u64 = 0x1268;
        const BLKBSZGET: u64 = 0x80081270;
        const BLKGETSIZE64: u64 = 0x80081272;
        let (size, bsize, ro) = {
            let d = self.dev.borrow();
            (d.size, d.bsize, d.flags & LO_FLAGS_READ_ONLY != 0)
        };
        Some(match req {
            BLKGETSIZE64 => copy_out(arg, &size.to_le_bytes()),
            BLKGETSIZE => copy_out(arg, &(size / SECTOR).to_le_bytes()),
            BLKSSZGET => copy_out(arg, &bsize.to_le_bytes()),
            BLKBSZGET => copy_out(arg, &(bsize as u64).to_le_bytes()),
            BLKROGET => copy_out(arg, &(ro as i32).to_le_bytes()),
            BLKFLSBUF => Ok(0),
            0x4C00..=0x4CFF => self.loop_ioctl(req, arg),
            _ => Err(-ENOTTY),
        })
    }
}

impl Drop for LoopFile {
    /// 閉じた (Linux の lo_release。開くのがしくじって OpenFile にならなかった口も): 最後の口なら、AUTOCLEAR か CLR_FD の
    /// 印があれば外す
    fn drop(&mut self) {
        let file = {
            let mut d = self.dev.borrow_mut();
            d.openers -= 1;
            d.held &= !self.hold;
            if d.openers > 0 {
                return;
            }
            if d.state == State::Bound && d.flags & LO_FLAGS_AUTOCLEAR != 0 {
                d.state = State::Rundown;
            }
            if d.state != State::Rundown {
                return;
            }
            d.offset = 0;
            d.sizelimit = 0;
            d.name = [0; LO_NAME_SIZE];
            d.flags = 0;
            d.size = 0;
            d.bsize = SECTOR as u32;
            d.state = State::Unbound;
            d.file.take()
        };
        // つないだファイルを閉じるのは借りを返してから (下の loop の release が呼ばれることがある)
        drop(file);
    }
}
