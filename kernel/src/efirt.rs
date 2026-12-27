// UEFI のランタイムサービス: ExitBootServices のあとも、ファームウェアの変数 (GetVariable、SetVariable、
// GetNextVariableName、QueryVariableInfo) と時計 (GetTime: RTC を ACPI に書かない機械の起動の時刻) を呼ぶ (efivarfs.rs が使う。Linux の drivers/firmware/efi/runtime-wrappers.c)
//
// EFI スタブ (efi.rs) が覚えたランタイムの領域 (メモリマップの EFI_MEMORY_RUNTIME) を、物理アドレスと同じ仮想アドレス
// (1:1) に写した表を作っておき、呼ぶあいだだけ TTBR0 をその表にする (SetVirtualAddressMap は呼ばない: UEFI では、
// 呼ばなければ 1:1 のまま呼べる)。カーネルの半分 (TTBR1) はそのままなので、引数のバッファとスタックはカーネルの
// もののまま渡せる。ランタイムの RAM は kalloc が使わない (kalloc::init)。
// ファームウェアは同時に呼べないので 1 つのロックで (割り込みも止める)。FP/SIMD のレジスタ (ユーザーのもの) と
// x18 (プラットフォームのレジスタ) は呼ぶ前と同じに戻す
use crate::arch::efientry::efi_rt_call;
use crate::arch::paging;
use crate::efi;
use crate::memlayout::{p2v, v2p};
use crate::spinlock::SpinLock;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub type Status = usize;
pub const SUCCESS: Status = 0;
const ERR: usize = 1 << 63;
pub const UNSUPPORTED: Status = ERR | 3;
pub const BUFFER_TOO_SMALL: Status = ERR | 5;
pub const DEVICE_ERROR: Status = ERR | 7;
pub const WRITE_PROTECTED: Status = ERR | 8;
pub const OUT_OF_RESOURCES: Status = ERR | 9;
pub const NOT_FOUND: Status = ERR | 14;
pub const ABORTED: Status = ERR | 21;
pub const SECURITY_VIOLATION: Status = ERR | 26;

// EFI_RUNTIME_SERVICES の中の場所
const RT_GET_TIME: usize = 0x18;
const RT_GET_VARIABLE: usize = 0x48;
const RT_GET_NEXT_VARIABLE_NAME: usize = 0x50;
const RT_SET_VARIABLE: usize = 0x58;
const RT_QUERY_VARIABLE_INFO: usize = 0x80;
/// 表の頭の HeaderSize (QueryVariableInfo は UEFI 2.0 から: 表がそこまであるか)
const RT_HDR_SIZE: usize = 12;

/// 1:1 の表の物理アドレス。0 ならランタイムサービスはない
static ROOT: crate::cell::Early<usize> = crate::cell::Early::new(0);
static LOCK: SpinLock<()> = SpinLock::new(());
/// ファームウェアを呼んでいる CPU (番号 + 1)
static CALLER: AtomicUsize = AtomicUsize::new(0);
/// 呼んだら、ファームウェアの中で例外が出た。もう呼ばない
static BROKEN: AtomicBool = AtomicBool::new(false);

/// ランタイムサービスがあるか (BROKEN になってもかわらない。/sys/firmware/efi も Linux と同じく残る)
pub fn available() -> bool {
    *ROOT.get() != 0
}

/// カーネルの中の例外 (番地 pc で、addr にさわって): ファームウェアの中なら、呼んだところへもどる番地 (呼んだ人には ABORTED)。
/// 使ってよいと言っていないメモリにさわるファームウェアがある (Linux の efi_crash_gracefully_on_page_fault も、もう呼ばないことにして進む)
pub fn fault(pc: usize, addr: usize) -> Option<usize> {
    if CALLER.load(Ordering::Relaxed) != crate::smp::id() + 1 || pc >= paging::MAXVA {
        return None;
    }
    BROKEN.store(true, Ordering::Relaxed);
    crate::println!("efi: [Firmware Bug]: a runtime service faulted at {:#x} (address {:#x}), runtime services disabled", pc, addr);
    Some(crate::arch::efientry::rt_fault_pc())
}

/// 起動のとき (kalloc のあと): 1:1 の表を作る。Linux と同じく「efi: EFI v2.7 by EDK II」と出す
pub fn init() {
    let rt = efi::runtime();
    if rt.runtime == 0 {
        return;
    }
    let vendor = core::str::from_utf8(&rt.vendor[..rt.vendor.iter().position(|&c| c == 0).unwrap_or(rt.vendor.len())]).unwrap_or("?");
    let (major, minor) = (rt.uefi_revision >> 16, rt.uefi_revision & 0xffff);
    if minor % 10 == 0 {
        crate::println!("efi: EFI v{}.{} by {}", major, minor / 10, vendor);
    } else {
        crate::println!("efi: EFI v{}.{}.{} by {}", major, minor / 10, minor % 10, vendor);
    }
    let mut tables = alloc::string::String::new();
    for (name, a) in [("ACPI 2.0", rt.acpi20), ("ACPI", rt.acpi), ("SMBIOS 3.0", rt.smbios3), ("SMBIOS", rt.smbios)] {
        if a != 0 {
            tables.push_str(&alloc::format!(" {}={:#x}", name, a));
        }
    }
    if !tables.is_empty() {
        crate::println!("efi:{}", tables);
    }
    // efi=noruntime: ファームウェアを呼ばない (Linux と同じ。efivarfs はなくなる)
    if crate::dtb::arg("efi").is_some_and(|a| a.split(',').any(|o| o == "noruntime")) {
        crate::println!("efi: runtime services disabled (efi=noruntime)");
        return;
    }
    let Some(root) = crate::kalloc::alloc() else { return };
    let root = root as *mut u64;
    paging::kernel_half(root);
    for d in &rt.map[..rt.n] {
        let (pa, pages, attr) = (d[1] as usize, d[2] as usize, d[3]);
        if pa + pages * 4096 > paging::MAXVA {
            crate::println!("efi: runtime region {:#x} is too high, runtime services disabled", pa);
            return;
        }
        // キャッシュできるもの (RAM) は通常のメモリで実行してよい (XP なら実行しない、RO なら書けない)。
        // ほか (フラッシュ、RTC などの MMIO) はデバイスで実行しない
        for i in 0..pages {
            let a = pa + i * 4096;
            if map(root, a, paging::firmware_pte(a, attr & efi::MEM_WB != 0, attr & efi::MEM_RO == 0, attr & efi::MEM_XP == 0)).is_none() {
                crate::println!("efi: no memory for the runtime map");
                return;
            }
        }
    }
    ROOT.set(v2p(root as usize));
}

/// 1:1 の表に 1 ページ
fn map(root: *mut u64, va: usize, pte: u64) -> Option<()> {
    let mut t = root;
    for level in paging::ROOT_LEVEL..3 {
        let e = unsafe { t.add((va >> (12 + 9 * (3 - level))) & 511) };
        if unsafe { *e } & paging::PTE_VALID == 0 {
            let p = crate::kalloc::alloc()?;
            unsafe { *e = paging::table_pte(v2p(p as usize)) };
        }
        t = p2v((unsafe { *e } & paging::PTE_ADDR) as usize) as *mut u64;
    }
    unsafe { *t.add((va >> 12) & 511) = pte };
    Some(())
}

/// EFI_RUNTIME_SERVICES の off の関数を、1:1 の表に切りかえて呼ぶ
fn call(off: usize, a: [usize; 5]) -> Status {
    let root = *ROOT.get();
    if root == 0 {
        return UNSUPPORTED;
    }
    let rt = efi::runtime().runtime as usize;
    // 表がそこまであるか (頭の HeaderSize)
    let hdr = unsafe { core::ptr::read_volatile(p2v(rt + RT_HDR_SIZE) as *const u32) } as usize;
    if off + 8 > hdr {
        return UNSUPPORTED;
    }
    let f = unsafe { core::ptr::read_volatile(p2v(rt + off) as *const usize) };
    if f == 0 {
        return UNSUPPORTED;
    }
    let go = || paging::with_low(root, || unsafe { efi_rt_call(f, a[0], a[1], a[2], a[3], a[4]) });
    if crate::lastwords::dying() {
        // 止めた CPU がファームウェアの中にいたなら、呼べない。もどす人もいないので、FP のレジスタはそのまま (NMI の小さなスタックかもしれない)
        let Some(_g) = LOCK.try_lock() else { return ABORTED };
        return alone(go);
    }
    let _g = LOCK.lock();
    let fp = crate::proc::fp_snapshot();
    let r = alone(go);
    crate::proc::fp_restore(&fp);
    r
}

/// LOCK を持って go を: この CPU が呼んでいる印をつけて (fault)。もう呼べなければ、Linux と同じ DEVICE_ERROR (EIO)
fn alone(go: impl FnOnce() -> Status) -> Status {
    if BROKEN.load(Ordering::Relaxed) {
        return DEVICE_ERROR;
    }
    CALLER.store(crate::smp::id() + 1, Ordering::Relaxed);
    let r = go();
    CALLER.store(0, Ordering::Relaxed);
    r
}

/// たしかめ用: ファームウェアに、写していないところを読ませる
pub fn make_fault() {
    let (mut attr, mut size) = (0u32, 0usize);
    let r = call(RT_GET_VARIABLE, [0x10, 0x10, &raw mut attr as usize, &raw mut size as usize, 0]);
    crate::println!("efi: GetVariable of a bad address: {:#x}", r);
}

/// EFI_TIME (16 バイト)
#[repr(C, align(8))]
struct EfiTime {
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    _pad1: u8,
    nanosecond: u32,
    _timezone: i16,
    _daylight: u8,
    _pad2: u8,
}

/// GetTime: ファームウェアの時計 (RTC) の時刻を 1970 からの秒に。Linux の rtc-efi と同じく、タイムゾーンと夏時間は見ない
/// (UTC とみる)。ランタイムサービスがないか、ありえない日時なら None
pub fn get_time() -> Option<u64> {
    let mut t = EfiTime { year: 0, month: 0, day: 0, hour: 0, minute: 0, second: 0, _pad1: 0, nanosecond: 0, _timezone: 0, _daylight: 0, _pad2: 0 };
    if call(RT_GET_TIME, [&mut t as *mut EfiTime as usize, 0, 0, 0, 0]) != SUCCESS {
        return None;
    }
    crate::timer::epoch_of(t.year as i64, t.month as i64, t.day as i64, t.hour as u64, t.minute as u64, t.second as u64)
}

/// UEFI の変数の名前 (UTF-16、NUL で終わる) と GUID
#[repr(C, align(8))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Guid(pub [u8; 16]);

/// GetVariable: 中身を buf へ。(状態, 属性, 大きさ)。buf が小さければ BUFFER_TOO_SMALL と要る大きさ
pub fn get_variable(name: &[u16], guid: &Guid, buf: &mut [u8]) -> (Status, u32, usize) {
    let mut attr = 0u32;
    let mut size = buf.len();
    let data = if buf.is_empty() { 0 } else { buf.as_mut_ptr() as usize };
    let r = call(RT_GET_VARIABLE, [name.as_ptr() as usize, guid as *const Guid as usize, &mut attr as *mut u32 as usize, &mut size as *mut usize as usize, data]);
    (r, attr, size)
}

/// GetVariable の中身をみな: (属性, 中身)
pub fn read_variable(name: &[u16], guid: &Guid) -> Result<(u32, Vec<u8>), Status> {
    let mut buf = Vec::new();
    loop {
        let (r, attr, size) = get_variable(name, guid, &mut buf);
        match r {
            SUCCESS => {
                buf.truncate(size);
                return Ok((attr, buf));
            }
            BUFFER_TOO_SMALL if size > buf.len() => buf = vec![0; size],
            e => return Err(e),
        }
    }
}

/// 変数の中身の大きさ (GetVariable を 0 バイトで: Linux の efivar_entry_size)
pub fn variable_size(name: &[u16], guid: &Guid) -> Result<usize, Status> {
    match get_variable(name, guid, &mut []) {
        (BUFFER_TOO_SMALL, _, size) => Ok(size),
        // 0 バイトの変数はない (SetVariable の 0 バイトは消すこと) が、あれば 0
        (SUCCESS, _, size) => Ok(size),
        (e, _, _) => Err(e),
    }
}

/// SetVariable (data が空なら消す。APPEND_WRITE なら足す)
pub fn set_variable(name: &[u16], guid: &Guid, attr: u32, data: &[u8]) -> Status {
    let p = if data.is_empty() { 0 } else { data.as_ptr() as usize };
    call(RT_SET_VARIABLE, [name.as_ptr() as usize, guid as *const Guid as usize, attr as usize, data.len(), p])
}

/// 変数の一覧 (GetNextVariableName をくりかえす): (名前 (NUL なし), GUID)
pub fn variables() -> Result<Vec<(Vec<u16>, Guid)>, Status> {
    let mut out = Vec::new();
    // (512 バイトより大きいと言うと、ことわるファームウェアがある: Linux の efivar_init)
    let mut name: Vec<u16> = vec![0; 256];
    let mut guid = Guid([0; 16]);
    loop {
        let mut size = name.len() * 2;
        let r = call(RT_GET_NEXT_VARIABLE_NAME, [&mut size as *mut usize as usize, name.as_mut_ptr() as usize, &mut guid as *mut Guid as usize, 0, 0]);
        match r {
            SUCCESS => {
                let n = name.iter().position(|&c| c == 0).unwrap_or(name.len());
                out.push((name[..n].to_vec(), guid));
            }
            // 名前の入れものが小さい: 大きくして同じところから (いまの名前は変わっていない)
            BUFFER_TOO_SMALL if size / 2 > name.len() => name.resize(size / 2, 0),
            NOT_FOUND => return Ok(out),
            e => return Err(e),
        }
        if out.len() > 4096 {
            // ファームウェアがまちがって同じものを返しつづけるとき
            return Ok(out);
        }
    }
}

/// QueryVariableInfo: (全部の大きさ, 残り, 1 つの変数の上限)
pub fn query_variable_info(attr: u32) -> Result<(u64, u64, u64), Status> {
    let (mut total, mut left, mut max) = (0u64, 0u64, 0u64);
    match call(RT_QUERY_VARIABLE_INFO, [attr as usize, &mut total as *mut u64 as usize, &mut left as *mut u64 as usize, &mut max as *mut u64 as usize, 0]) {
        SUCCESS => Ok((total, left, max)),
        e => Err(e),
    }
}

/// UEFI の状態を Linux の errno に (efi_status_to_err)
pub fn errno(s: Status) -> i64 {
    match s {
        SUCCESS => 0,
        OUT_OF_RESOURCES => -28,
        DEVICE_ERROR => -5,
        WRITE_PROTECTED => -30,
        SECURITY_VIOLATION => -13,
        NOT_FOUND => -2,
        ABORTED => -4,
        _ => -22,
    }
}
