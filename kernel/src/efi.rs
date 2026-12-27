// EFI スタブ: UEFI のファームウェア (や systemd-boot / GRUB) からアプリとして呼ばれたとき
//
// UEFI はこの Image を好きな場所に読み込み、恒等写像の MMU を入れたまま efi_entry を呼ぶ。
// カーネルは RAM の先頭 + 0x80000 で動く作りなので (boot.rs)、
//   1. 設定テーブルから DTB を探し、LoadOptions (systemd-boot の options や UEFI シェルの引数) を
//      カーネルのコマンドラインとして覚える。EFI_RNG_PROTOCOL があれば乱数を 32 バイトもらっておく (rand のもと)。
//      ブートローダーの initrd は、x86_64 の CPU のマイクロコードだけに使う (arch の efientry.rs)
//   2. メモリマップから RAM の先頭を探し、RAM の先頭 + 0x80000 を AllocatePages で押さえる
//   3. ExitBootServices。そのときのメモリマップから、あとも使えるランタイムサービスの領域 (EFI_MEMORY_RUNTIME) を
//      覚えておく (efirt.rs が呼ぶ。kalloc はそこを使わない)
//   4. そこへ自分を写し、キャッシュを掃き出し、MMU とキャッシュを切って primary へ (x0 = DTB)
// ここはリンクした場所 (上位アドレス) ではないところで動くので、PC 相対でしか
// 読み書きしない (パニックしない。static は adrp で PC 相対に指されるので、写す前の自分に書ける)。
use crate::arch::efientry::{self, efi_enter, place};
use core::ptr::read_volatile;

type Status = usize;
const EFI_SUCCESS: Status = 0;
const EFI_LOAD_ERROR: Status = (1 << 63) | 1;

// EFI_SYSTEM_TABLE / EFI_BOOT_SERVICES の中の場所
const ST_FW_VENDOR: usize = 0x18;
const ST_FW_REVISION: usize = 0x20;
const ST_CONOUT: usize = 0x40;
const ST_RUNTIME: usize = 0x58;
const ST_BOOT_SERVICES: usize = 0x60;
const ST_NUM_TABLES: usize = 0x68;
const ST_TABLES: usize = 0x70;
const BS_ALLOCATE_PAGES: usize = 0x28;
const BS_GET_MEMORY_MAP: usize = 0x38;
const BS_ALLOCATE_POOL: usize = 0x40;
const BS_HANDLE_PROTOCOL: usize = 0x98;
const BS_FREE_POOL: usize = 0x48;
const BS_LOCATE_DEVICE_PATH: usize = 0xb8;
const BS_EXIT_BOOT_SERVICES: usize = 0xe8;
const BS_LOCATE_HANDLE_BUFFER: usize = 0x138;
const BS_LOCATE_PROTOCOL: usize = 0x140;
const ALLOCATE_ADDRESS: usize = 2;
const LOADER_CODE: usize = 1;
const LOADER_DATA: usize = 2;
const ACPI_RECLAIM: usize = 9;

/// DTB の設定テーブルの GUID (b1b621d5-f19c-41a5-830b-d9152c69aae0)
/// EFI_LOADED_IMAGE_PROTOCOL (5b1b31a1-9562-11d2-8e3f-00a0c969723b) と、その中の LoadOptionsSize / LoadOptions
const LOADED_IMAGE_GUID: [u8; 16] = [0xa1, 0x31, 0x1b, 0x5b, 0x62, 0x95, 0xd2, 0x11, 0x8e, 0x3f, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b];
const LI_OPTIONS_SIZE: usize = 0x30;
const LI_OPTIONS: usize = 0x38;

/// Linux の COMMAND_LINE_SIZE (arm64 と x86) と同じ。こえたら、とちゅうまでを使わずに、なかったことにする
const CMDLINE_SIZE: usize = 2048;
/// UEFI から渡されたコマンドライン (NUL まで)。bss は primary で消されるので .data に置く
#[unsafe(link_section = ".data")]
static CMDLINE: crate::cell::Early<[u8; CMDLINE_SIZE]> = crate::cell::Early::new([0; CMDLINE_SIZE]);

/// UEFI から起動したときのコマンドライン (DTB の bootargs より優先する)
pub fn cmdline() -> Option<&'static str> {
    let b = CMDLINE.get();
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    core::str::from_utf8(&b[..n]).ok().map(str::trim).filter(|s| !s.is_empty())
}

/// LoadOptions (UTF-16) を CMDLINE へ。表示できる ASCII だけのときだけ (ブートメニューの
/// 項目は文字列でないデータを渡してくることがある)
unsafe fn save_options(image: usize, bs: usize, st: usize) {
    unsafe {
        let handle: extern "efiapi" fn(usize, usize, usize) -> Status = core::mem::transmute(rd64(bs + BS_HANDLE_PROTOCOL));
        let mut li = 0usize;
        if handle(image, LOADED_IMAGE_GUID.as_ptr() as usize, &mut li as *mut usize as usize) != EFI_SUCCESS || li == 0 {
            return;
        }
        let size = read_volatile((li + LI_OPTIONS_SIZE) as *const u32) as usize;
        let opts = rd64(li + LI_OPTIONS);
        if opts == 0 || size < 2 {
            return;
        }
        let buf = CMDLINE.get_mut();
        let mut n = 0;
        for i in 0..size / 2 {
            let c = read_volatile((opts + i * 2) as *const u16);
            if c == 0 {
                break;
            }
            if !(0x20..0x7f).contains(&c) || n + 1 >= buf.len() {
                buf[0] = 0;
                return;
            }
            buf[n] = c as u8;
            n += 1;
        }
        buf[n] = 0;
        if n > 0 {
            say(st, b"aios: command line from LoadOptions\n");
        }
    }
}

/// EFI_LOAD_FILE2_PROTOCOL (4006c0c1-fcb3-403e-996d-4a6c8724e06d)
const LOAD_FILE2_GUID: [u8; 16] = [0xc1, 0xc0, 0x06, 0x40, 0xb3, 0xfc, 0x3e, 0x40, 0x99, 0x6d, 0x4a, 0x6c, 0x87, 0x24, 0xe0, 0x6d];
/// initrd をくれる装置のパス (Linux の LINUX_EFI_INITRD_MEDIA_GUID、5568e427-68fc-4f3d-ac74-ca555231cc68) と、その終わり
const INITRD_PATH: [u8; 24] = [4, 3, 20, 0, 0x27, 0xe4, 0x68, 0x55, 0xfc, 0x68, 0x3d, 0x4f, 0xac, 0x74, 0xca, 0x55, 0x52, 0x31, 0xcc, 0x68, 0x7f, 0xff, 4, 0];

/// ブートローダーの initrd を読んで、arch にわたす (Linux の efi_load_initrd_dev_path)。arch が選んだところだけを残す
unsafe fn read_initrd(bs: usize) {
    unsafe {
        let (mut path, mut handle, mut lf, mut size, mut buf) = (INITRD_PATH.as_ptr() as usize, 0usize, 0usize, 0usize, 0usize);
        let locate: extern "efiapi" fn(usize, usize, usize) -> Status = core::mem::transmute(rd64(bs + BS_LOCATE_DEVICE_PATH));
        let protocol: extern "efiapi" fn(usize, usize, usize) -> Status = core::mem::transmute(rd64(bs + BS_HANDLE_PROTOCOL));
        let guid = LOAD_FILE2_GUID.as_ptr() as usize;
        if locate(guid, &mut path as *mut usize as usize, &mut handle as *mut usize as usize) != EFI_SUCCESS
            || protocol(handle, guid, &mut lf as *mut usize as usize) != EFI_SUCCESS
            || lf == 0
        {
            return;
        }
        let load: Fn5 = core::mem::transmute(rd64(lf));
        // はじめは大きさだけ (EFI_BUFFER_TOO_SMALL)
        load(lf, path, 0, &mut size as *mut usize as usize, 0);
        let pool: extern "efiapi" fn(usize, usize, usize) -> Status = core::mem::transmute(rd64(bs + BS_ALLOCATE_POOL));
        if size == 0 || pool(LOADER_DATA, size, &mut buf as *mut usize as usize) != EFI_SUCCESS {
            return;
        }
        if load(lf, path, 0, &mut size as *mut usize as usize, buf) == EFI_SUCCESS && let Some(part) = efientry::initrd(core::slice::from_raw_parts(buf as *const u8, size)) {
            // カーネルがつぶさない種類 (save_memory の穴になる) のページに、4 GiB より下で (AllocateMaxAddress)
            let alloc: Fn4 = core::mem::transmute(rd64(bs + BS_ALLOCATE_PAGES));
            let mut at = 0xffff_ffffusize;
            if alloc(1, ACPI_RECLAIM, part.len().div_ceil(4096), &mut at as *mut usize as usize) == EFI_SUCCESS {
                core::ptr::copy_nonoverlapping(part.as_ptr(), at as *mut u8, part.len());
                efientry::kept(at, part.len());
            }
        }
        let free: extern "efiapi" fn(usize) -> Status = core::mem::transmute(rd64(bs + BS_FREE_POOL));
        free(buf);
    }
}

const DTB_GUID: [u8; 16] = [0xd5, 0x21, 0xb6, 0xb1, 0x9c, 0xf1, 0xa5, 0x41, 0x83, 0x0b, 0xd9, 0x15, 0x2c, 0x69, 0xaa, 0xe0];

/// EFI_RNG_PROTOCOL (3152bca5-eade-433d-862e-c01cdc291f44)。GetRNG は 2 つめ (+8)
const RNG_GUID: [u8; 16] = [0xa5, 0xbc, 0x52, 0x31, 0xde, 0xea, 0x3d, 0x43, 0x86, 0x2e, 0xc0, 0x1c, 0xdc, 0x29, 0x1f, 0x44];

/// UEFI からもらった乱数: 頭の 1 バイトが長さ。bss は primary で消されるので .data に置く
#[unsafe(link_section = ".data")]
static SEED: crate::cell::Early<[u8; 33]> = crate::cell::Early::new([0; 33]);

/// EFI_RNG_PROTOCOL があれば 32 バイトを SEED へ (ExitBootServices のあとは使えないので、いま)
unsafe fn save_seed(bs: usize, st: usize) {
    unsafe {
        let locate: extern "efiapi" fn(usize, usize, usize) -> Status = core::mem::transmute(rd64(bs + BS_LOCATE_PROTOCOL));
        let mut rng = 0usize;
        if locate(RNG_GUID.as_ptr() as usize, 0, &mut rng as *mut usize as usize) != EFI_SUCCESS || rng == 0 {
            return;
        }
        // GetRNG(This, RNGAlgorithm (NULL: ファームウェアのふつうのもの), RNGValueLength, RNGValue)
        let get: Fn4 = core::mem::transmute(rd64(rng + 8));
        let buf = SEED.get_mut().as_mut_ptr();
        if get(rng, 0, 32, buf.add(1) as usize) == EFI_SUCCESS {
            core::ptr::write_volatile(buf, 32);
            say(st, b"aios: 32 random bytes from EFI_RNG_PROTOCOL\n");
        }
    }
}

/// EFI_GRAPHICS_OUTPUT_PROTOCOL (9042a9de-23dc-4a38-96fb-7aded080516a) と EFI_SIMPLE_TEXT_OUTPUT_PROTOCOL
/// (387477c2-69c7-11d2-8e39-00a0c969723b)
const GOP_GUID: [u8; 16] = [0xde, 0xa9, 0x42, 0x90, 0xdc, 0x23, 0x38, 0x4a, 0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a];
const TEXT_GUID: [u8; 16] = [0xc2, 0x77, 0x74, 0x38, 0xc7, 0x69, 0xd2, 0x11, 0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b];

/// ファームウェアが映している画面 (main.rs が fbcon.rs に渡す)
#[unsafe(link_section = ".data")]
static SCREEN: crate::cell::Early<crate::fbcon::Screen> = crate::cell::Early::new(crate::fbcon::Screen { base: 0, w: 0, h: 0, stride: 0, mask: [0; 3] });

pub fn screen() -> &'static crate::fbcon::Screen {
    SCREEN.get()
}

/// 映している画面を覚える (Linux の libstub の setup_gop): GOP のあるもののうち、じかに書けるもの。文字の画面 (ConOut) の
/// あるものを先に
unsafe fn save_screen(bs: usize) {
    unsafe {
        let locate: Fn5 = core::mem::transmute(rd64(bs + BS_LOCATE_HANDLE_BUFFER));
        let handle: extern "efiapi" fn(usize, usize, usize) -> Status = core::mem::transmute(rd64(bs + BS_HANDLE_PROTOCOL));
        let (mut n, mut handles) = (0usize, 0usize);
        // ByProtocol
        if locate(2, GOP_GUID.as_ptr() as usize, 0, &mut n as *mut usize as usize, &mut handles as *mut usize as usize) != EFI_SUCCESS {
            return;
        }
        let out = SCREEN.get_mut();
        for i in 0..n {
            let h = rd64(handles + i * 8);
            let (mut gop, mut text) = (0usize, 0usize);
            if handle(h, GOP_GUID.as_ptr() as usize, &mut gop as *mut usize as usize) != EFI_SUCCESS || gop == 0 {
                continue;
            }
            // Mode: 番号の数、番号、Info、Info の大きさ、FrameBufferBase
            let mode = rd64(gop + 0x18);
            let info = if mode == 0 { 0 } else { rd64(mode + 8) };
            if info == 0 {
                continue;
            }
            let at = |o: usize| read_volatile((info + o) as *const u32);
            // 点の形: 0 は R G B の順のバイト、1 は B G R、2 はビットで、3 はじかには書けない
            let mask = match at(12) {
                0 => [0xff, 0xff00, 0xff_0000],
                1 => [0xff_0000, 0xff00, 0xff],
                2 => [at(16), at(20), at(24)],
                _ => continue,
            };
            // 4 バイトの点だけ (ビットで書いてあれば、使うビットのいちばん上で分かる)
            if at(12) == 2 && (mask[0] | mask[1] | mask[2] | at(28)) >> 24 == 0 {
                continue;
            }
            let s = crate::fbcon::Screen { base: rd64(mode + 0x18) as u64, w: at(4), h: at(8), stride: at(32), mask };
            if s.base == 0 || s.base % 4 != 0 || s.w == 0 || s.h == 0 || s.stride < s.w || s.stride > 1 << 16 || s.h > 1 << 16 {
                continue;
            }
            let shown = handle(h, TEXT_GUID.as_ptr() as usize, &mut text as *mut usize as usize) == EFI_SUCCESS;
            if out.base == 0 || shown {
                *out = s;
                if shown {
                    return;
                }
            }
        }
    }
}

/// ランタイムの領域の数の上限 (QEMU の AAVMF で 20 ほど。本物の PC はもっと細かいことがある)
pub const RT_MAX: usize = 128;
/// メモリマップの属性: キャッシュできる (WB)、書けない (RO)、実行しない (XP)、ランタイム
pub const MEM_WB: u64 = 1 << 3;
pub const MEM_XP: u64 = 1 << 14;
pub const MEM_RO: u64 = 1 << 17;
const MEM_RUNTIME: u64 = 1 << 63;

/// UEFI のランタイムサービス (ExitBootServices のあとも呼べるもの。efirt.rs) を呼ぶのに要るもの
#[derive(Clone, Copy)]
pub struct Runtime {
    /// EFI_SYSTEM_TABLE と EFI_RUNTIME_SERVICES の物理アドレス (UEFI から起動していなければ 0)
    pub systab: u64,
    pub runtime: u64,
    /// UEFI の版 (表の頭の Revision: 0x0002_0046 なら 2.70) とファームウェアの版
    pub uefi_revision: u32,
    pub fw_revision: u32,
    /// ファームウェアの名前 (FirmwareVendor。ASCII の範囲だけ。NUL まで)
    pub vendor: [u8; 32],
    /// 設定テーブル: ACPI 2.0、ACPI、SMBIOS 3、SMBIOS (/sys/firmware/efi/systab。なければ 0)
    pub acpi20: u64,
    pub acpi: u64,
    pub smbios3: u64,
    pub smbios: u64,
    /// メモリマップのうち EFI_MEMORY_RUNTIME のもの: (種類, 物理アドレス, ページ数, 属性)
    pub n: usize,
    pub map: [[u64; 4]; RT_MAX],
}

/// bss は primary で消されるので .data に置く
#[unsafe(link_section = ".data")]
static RT: crate::cell::Early<Runtime> = crate::cell::Early::new(Runtime {
    systab: 0,
    runtime: 0,
    uefi_revision: 0,
    fw_revision: 0,
    vendor: [0; 32],
    acpi20: 0,
    acpi: 0,
    smbios3: 0,
    smbios: 0,
    n: 0,
    map: [[0; 4]; RT_MAX],
});

pub fn runtime() -> &'static Runtime {
    RT.get()
}

/// DTB なしで (ACPI で) 起こしたとき、RAM の大きさと使えないところは EFI のメモリマップから (Linux の
/// efi_init と reserve_regions)。ExitBootServices のときのマップの RAM の範囲 [lo, hi) と、そのうちの使えないところ
/// (すき間、Reserved、ACPI Reclaim と NVS、MMIO、ランタイム): kalloc がよける
pub const MEM_MAX: usize = 128;

#[derive(Clone, Copy)]
pub struct Mem {
    pub lo: u64,
    pub hi: u64,
    pub n: usize,
    pub hole: [[u64; 2]; MEM_MAX],
}

#[unsafe(link_section = ".data")]
static MEM: crate::cell::Early<Mem> = crate::cell::Early::new(Mem { lo: 0, hi: 0, n: 0, hole: [[0; 2]; MEM_MAX] });

/// メモリマップから作った、RAM の範囲と穴 (なければ lo = hi = 0)
fn mem() -> &'static Mem {
    MEM.get()
}

/// その穴 (使えないところ [はじめ, 終わり)。重ならない)
pub fn holes() -> &'static [[u64; 2]] {
    &mem().hole[..mem().n]
}

pub fn memory() -> Option<(u64, u64)> {
    let m = mem();
    (m.hi > m.lo).then_some((m.lo, m.hi - m.lo))
}

/// pa が使える RAM の中か (4 GiB の下の、装置のための穴は RAM の範囲の中にある。メモリマップを見ていなければ false)
pub fn in_ram(pa: u64) -> bool {
    (mem().lo..mem().hi).contains(&pa) && !holes().iter().any(|h| (h[0]..h[1]).contains(&pa))
}

/// kalloc::init の前に (DTB なしのときだけ): 使えないところを kalloc によける
pub fn reserve_firmware() {
    let m = mem();
    for h in &m.hole[..m.n] {
        crate::kalloc::reserve(h[0] as usize, (h[1] - h[0]) as usize);
    }
}

/// メモリマップの i 番目: (種類, はじめ, 終わり)
unsafe fn desc(buf: usize, desc_size: usize, i: usize) -> (u32, u64, u64) {
    unsafe {
        let d = buf + i * desc_size;
        (read_volatile(d as *const u32), rd64(d + 8) as u64, rd64(d + 8) as u64 + rd64(d + 24) as u64 * 4096)
    }
}

/// ExitBootServices のあとのマップ (か、UEFI でないファームウェアのもの: arch の boot) から MEM を作る。desc(i) は n こ:
/// (EFI の種類, はじめ, 終わり)。使える種類: LoaderCode / Data、BootServicesCode / Data、Conventional
pub fn save_memory(n: usize, desc: impl Fn(usize) -> (u32, u64, u64)) {
    {
        let m = MEM.get_mut();
        // RAM の範囲: RAM の種類 (1..=10 と 14: Persistent)
        let (mut lo, mut hi) = (u64::MAX, 0u64);
        for i in 0..n {
            let (ty, a, b) = desc(i);
            if (1..=10).contains(&ty) || ty == 14 {
                lo = lo.min(a);
                hi = hi.max(b);
            }
        }
        if lo >= hi {
            return;
        }
        // 番地の順に (マップはふつう並んでいるが、決まりではない): 次に小さいものを選びながら、すき間と使えないものを穴に
        fn hole(m: &mut Mem, hs: u64, he: u64) -> bool {
            if he <= hs {
                return true;
            }
            if m.n > 0 && m.hole[m.n - 1][1] >= hs {
                m.hole[m.n - 1][1] = m.hole[m.n - 1][1].max(he);
            } else if m.n < MEM_MAX {
                m.hole[m.n] = [hs, he];
                m.n += 1;
            } else {
                return false;
            }
            true
        }
        let mut cur = lo;
        let mut prev: Option<u64> = None;
        loop {
            let mut best: Option<(u32, u64, u64)> = None;
            for i in 0..n {
                let (ty, a, b) = desc(i);
                if prev.is_some_and(|p| a <= p) || a >= hi || b <= lo {
                    continue;
                }
                if best.is_none_or(|(_, x, _)| a < x) {
                    best = Some((ty, a, b));
                }
            }
            let Some((ty, a, b)) = best else { break };
            prev = Some(a);
            let usable = matches!(ty, 1 | 2 | 3 | 4 | 7);
            // 穴が多すぎれば、そこから上は使わない
            if !hole(m, cur, a) {
                hi = cur;
                break;
            }
            if !usable && !hole(m, a.max(cur), b) {
                hi = a.max(cur);
                break;
            }
            cur = cur.max(b);
        }
        m.lo = lo;
        m.hi = hi;
    }
}

/// コマンドラインの mem=大きさ (そこから上は使わない) と、memmap=大きさ$はじめ[,…] (そこは使わない: こわれたメモリをよける)。memmap=大きさ
/// だけなら mem= と同じ (Linux の arch/x86/kernel/e820.c の parse_memopt と parse_memmap_one)。save_memory のあと、set_ram の前に
pub fn memory_args() {
    let m = MEM.get_mut();
    for w in crate::dtb::bootargs().unwrap_or("").split_whitespace() {
        let list = w.strip_prefix("memmap=").or(w.strip_prefix("mem=")).unwrap_or("");
        for one in list.split(',').filter(|s| !s.is_empty()) {
            let (size, at) = one.split_once('$').map_or((one, None), |(a, b)| (a, Some(b)));
            let num = |s: &str| crate::tmpfs::memparse(s).filter(|(n, rest)| rest.is_empty() && *n < 1 << 52).map(|r| r.0);
            let ok = match (num(size), at.map(num)) {
                (Some(n), None) if n > m.lo => {
                    m.hi = m.hi.min(n & !0xfff);
                    true
                }
                (Some(n), Some(Some(at))) => hide(m, at & !0xfff, (at + n).next_multiple_of(4096)),
                _ => false,
            };
            if !ok {
                println!("mm: cannot use {:?} in {:?}", one, w);
            }
        }
    }
}

/// [a, b) も穴に (穴は番地の順で、重ならない)。穴が多すぎれば false
fn hide(m: &mut Mem, a: u64, b: u64) -> bool {
    let (mut a, mut b) = (a.max(m.lo), b.min(m.hi));
    if a >= b {
        return true;
    }
    // かさなるもの (とくっついているもの) は、1 つに
    let first = m.hole[..m.n].iter().position(|h| h[1] >= a).unwrap_or(m.n);
    let end = m.hole[..m.n].iter().position(|h| h[0] > b).unwrap_or(m.n);
    if first == end && m.n == MEM_MAX {
        return false;
    }
    for h in &m.hole[first..end] {
        (a, b) = (a.min(h[0]), b.max(h[1]));
    }
    m.hole.copy_within(end..m.n, first + 1);
    m.n = m.n - (end - first) + 1;
    m.hole[first] = [a, b];
    true
}

/// kalloc::init の前に: ランタイムサービスの RAM (キャッシュできるもの。ファームウェアがあとも使う) を kalloc によけてもらう
/// (Linux の efi_init の reserve_regions が memblock_reserve を呼ぶのと同じ向き: kalloc は UEFI を知らない)
pub fn reserve_runtime() {
    let rt = RT.get();
    for d in &rt.map[..rt.n] {
        if d[3] & MEM_WB != 0 {
            crate::kalloc::reserve(d[1] as usize, d[2] as usize * crate::memlayout::PGSIZE);
        }
    }
}

/// 設定テーブルの GUID: ACPI 2.0 (8868e871-e4f1-11d3-bc22-0080c73c8881)、ACPI (eb9d2d30-2d88-11d3-9a16-0090273fc14d)、
/// SMBIOS 3 (f2fd1544-9794-4a2c-992e-e5bbcf20e394)、SMBIOS (eb9d2d31-2d88-11d3-9a16-0090273fc14d)
const ACPI20_GUID: [u8; 16] = [0x71, 0xe8, 0x68, 0x88, 0xf1, 0xe4, 0xd3, 0x11, 0xbc, 0x22, 0x00, 0x80, 0xc7, 0x3c, 0x88, 0x81];
const ACPI_GUID: [u8; 16] = [0x30, 0x2d, 0x9d, 0xeb, 0x88, 0x2d, 0xd3, 0x11, 0x9a, 0x16, 0x00, 0x90, 0x27, 0x3f, 0xc1, 0x4d];
const SMBIOS3_GUID: [u8; 16] = [0x44, 0x15, 0xfd, 0xf2, 0x94, 0x97, 0x2c, 0x4a, 0x99, 0x2e, 0xe5, 0xbb, 0xcf, 0x20, 0xe3, 0x94];
const SMBIOS_GUID: [u8; 16] = [0x31, 0x2d, 0x9d, 0xeb, 0x88, 0x2d, 0xd3, 0x11, 0x9a, 0x16, 0x00, 0x90, 0x27, 0x3f, 0xc1, 0x4d];
/// EFI_RUNTIME_SERVICES の頭の印 ("RUNTSERV")
const RT_SIGNATURE: u64 = 0x5652_4553_544e_5552;

/// ExitBootServices の前に: 表のアドレス、版、名前、設定テーブル
unsafe fn save_runtime(st: usize) {
    unsafe {
        let rt = RT.get_mut();
        let runtime = rd64(st + ST_RUNTIME);
        if runtime == 0 || rd64(runtime) as u64 != RT_SIGNATURE {
            return;
        }
        rt.systab = st as u64;
        rt.runtime = runtime as u64;
        rt.uefi_revision = read_volatile((st + 8) as *const u32);
        rt.fw_revision = read_volatile((st + ST_FW_REVISION) as *const u32);
        let vendor = rd64(st + ST_FW_VENDOR);
        if vendor != 0 {
            let mut i = 0;
            while i + 1 < rt.vendor.len() {
                let c = read_volatile((vendor + i * 2) as *const u16);
                if c == 0 {
                    break;
                }
                rt.vendor[i] = if (0x20..0x7f).contains(&c) { c as u8 } else { b'?' };
                i += 1;
            }
        }
        let n = rd64(st + ST_NUM_TABLES);
        let tables = rd64(st + ST_TABLES);
        for i in 0..n {
            let e = tables + i * 24;
            let a = rd64(e + 16) as u64;
            if guid_eq(e, &ACPI20_GUID) {
                rt.acpi20 = a;
            } else if guid_eq(e, &ACPI_GUID) {
                rt.acpi = a;
            } else if guid_eq(e, &SMBIOS3_GUID) {
                rt.smbios3 = a;
            } else if guid_eq(e, &SMBIOS_GUID) {
                rt.smbios = a;
            }
        }
    }
}

/// ExitBootServices のあとに: そのときのメモリマップのランタイムの領域
unsafe fn save_runtime_map(buf: usize, map_size: usize, desc_size: usize) {
    unsafe {
        let rt = RT.get_mut();
        if rt.runtime == 0 {
            return;
        }
        for i in 0..map_size / desc_size {
            let d = buf + i * desc_size;
            let attr = rd64(d + 32) as u64;
            if attr & MEM_RUNTIME == 0 || rt.n >= RT_MAX {
                continue;
            }
            let e = rt.map.as_mut_ptr().add(rt.n) as *mut u64;
            core::ptr::write_volatile(e, read_volatile(d as *const u32) as u64);
            core::ptr::write_volatile(e.add(1), rd64(d + 8) as u64);
            core::ptr::write_volatile(e.add(2), rd64(d + 24) as u64);
            core::ptr::write_volatile(e.add(3), attr);
            rt.n += 1;
        }
    }
}

/// UEFI からもらった乱数を f に渡して消す (rand の池へ。なければ呼ばない)
pub fn take_seed(f: impl FnOnce(&[u8])) {
    let s = SEED.get_mut();
    let n = (s[0] as usize).min(32);
    if n > 0 {
        f(&s[1..1 + n]);
    }
    crate::crypto::wipe(s);
}

unsafe fn rd64(a: usize) -> usize {
    unsafe { read_volatile(a as *const u64) as usize }
}

type Fn2 = extern "efiapi" fn(usize, usize) -> Status;
type Fn4 = extern "efiapi" fn(usize, usize, usize, usize) -> Status;
type Fn5 = extern "efiapi" fn(usize, usize, usize, usize, usize) -> Status;

/// [dest, dest + size) が、メモリマップでみな ExitBootServices のあとに使ってよいもの (LoaderCode/Data、
/// BootServicesCode/Data、Conventional) でおおわれているか (ACPI の表、ランタイムサービス、MMIO、穴があればだめ)
unsafe fn reusable(buf: usize, map_size: usize, desc_size: usize, dest: usize, size: usize) -> bool {
    let mut covered = 0;
    for i in 0..map_size / desc_size {
        let d = buf + i * desc_size;
        let ty = unsafe { read_volatile(d as *const u32) };
        let (a, n) = unsafe { (rd64(d + 8), rd64(d + 24) * 4096) };
        let (lo, hi) = (a.max(dest), (a + n).min(dest + size));
        if lo >= hi {
            continue;
        }
        if !matches!(ty, 1..=4 | 7) {
            return false;
        }
        covered += hi - lo;
    }
    covered == size
}

/// [dest, dest + size) にかからない空きに size バイトを取る (上のほうから)。なければ 0。そこで走るので LoaderCode で
/// (新しい EDK2 は、LoaderData を実行できないページにする)
unsafe fn outside(alloc: Fn4, buf: usize, n: usize, desc_size: usize, dest: usize, size: usize) -> usize {
    for i in (0..n).rev() {
        let d = buf + i * desc_size;
        let (ty, a, len) = unsafe { (read_volatile(d as *const u32), rd64(d + 8), rd64(d + 24) * 4096) };
        let need = size.next_multiple_of(4096);
        if ty != 7 || len < need {
            continue;
        }
        for at in [a + len - need, a] {
            let mut addr = at;
            if (at + need <= dest || dest + size <= at)
                && alloc(ALLOCATE_ADDRESS, LOADER_CODE, need / 4096, &mut addr as *mut usize as usize) == EFI_SUCCESS
            {
                return at;
            }
        }
    }
    0
}

/// ConOut に ASCII を出す (UTF-16 に直して)
unsafe fn say(st: usize, msg: &[u8]) {
    unsafe {
        let conout = rd64(st + ST_CONOUT);
        if conout == 0 {
            return;
        }
        let mut buf = [0u16; 96];
        let mut n = 0;
        for &c in msg {
            if n + 2 >= buf.len() {
                break;
            }
            if c == b'\n' {
                buf[n] = b'\r' as u16;
                n += 1;
            }
            buf[n] = c as u16;
            n += 1;
        }
        buf[n] = 0;
        let output: Fn2 = core::mem::transmute(rd64(conout + 8));
        output(conout, buf.as_ptr() as usize);
    }
}

fn guid_eq(a: usize, b: &[u8; 16]) -> bool {
    (0..16).all(|i| unsafe { read_volatile((a + i) as *const u8) } == b[i])
}

#[unsafe(no_mangle)]
unsafe extern "C" fn efi_main(image: usize, st: usize, base: usize) -> Status {
    unsafe {
        say(st, b"aios: EFI stub\n");

        let bs = rd64(st + ST_BOOT_SERVICES);

        // 1. DTB
        let mut dtb = 0;
        let n = rd64(st + ST_NUM_TABLES);
        let tables = rd64(st + ST_TABLES);
        for i in 0..n {
            let e = tables + i * 24;
            if guid_eq(e, &DTB_GUID) {
                dtb = rd64(e + 16);
            }
        }
        // DTB がなければ ACPI の表 (ACPI 2.0 の RSDP) で起こす (UEFI の機械: kmain の acpi::init が読む)
        let mut acpi = false;
        for i in 0..n {
            acpi |= guid_eq(tables + i * 24, &ACPI20_GUID);
        }
        if dtb == 0 && !acpi {
            say(st, b"aios: no device tree or ACPI tables from the firmware\n");
            return EFI_LOAD_ERROR;
        }
        if dtb == 0 {
            say(st, b"aios: no device tree; using ACPI\n");
        }
        let dtb_size = if dtb == 0 { 0 } else { u32::from_be(read_volatile((dtb + 4) as *const u32)) as usize };
        save_options(image, bs, st);
        save_seed(bs, st);
        if efientry::INITRD {
            read_initrd(bs);
        }
        save_screen(bs);
        save_runtime(st);

        // 2. メモリマップ (RAM の先頭を探すのと、ExitBootServices の key に使う)
        let get_map: Fn5 = core::mem::transmute(rd64(bs + BS_GET_MEMORY_MAP));
        let pool: extern "efiapi" fn(usize, usize, usize) -> Status = core::mem::transmute(rd64(bs + BS_ALLOCATE_POOL));
        let exit: Fn2 = core::mem::transmute(rd64(bs + BS_EXIT_BOOT_SERVICES));
        let (mut map_size, mut key, mut desc_size, mut ver) = (0usize, 0usize, 0usize, 0u32);
        get_map(&mut map_size as *mut usize as usize, 0, &mut key as *mut usize as usize, &mut desc_size as *mut usize as usize, &mut ver as *mut u32 as usize);
        let cap = map_size + 8 * desc_size.max(48);
        let mut buf = 0usize;
        if pool(LOADER_DATA, cap, &mut buf as *mut usize as usize) != EFI_SUCCESS {
            return EFI_LOAD_ERROR;
        }
        map_size = cap;
        if get_map(&mut map_size as *mut usize as usize, buf, &mut key as *mut usize as usize, &mut desc_size as *mut usize as usize, &mut ver as *mut u32 as usize) != EFI_SUCCESS
            || desc_size == 0
        {
            say(st, b"aios: cannot get the memory map\n");
            return EFI_LOAD_ERROR;
        }
        // カーネルを置くところを arch に聞く。RAM の先頭: RAM の種類 (LoaderCode .. ACPI NVS と Persistent) でいちばん低いところの 1 GiB の頭。
        // 読み込まれた場所 (base) は RAM の上のほうのこともある (RAM が 1 GiB より大きいとき)
        let mut ram = base;
        for i in 0..map_size / desc_size {
            let d = buf + i * desc_size;
            let ty = read_volatile(d as *const u32);
            if (1..=10).contains(&ty) || ty == 14 {
                ram = ram.min(rd64(d + 8));
            }
        }

        // 3. 置くところ (aarch64 は RAM の先頭 + 0x80000) へ写す。Image ヘッダーの image_size (bss まで)
        let size = rd64(base + 0x10);
        let Some(dest) = place(base, ram, size, map_size / desc_size, |i| desc(buf, desc_size, i)) else {
            say(st, b"aios: no room for the kernel\n");
            return EFI_LOAD_ERROR;
        };
        // 読み込まれた Image を先に写しておくところ (0 は、読み込まれたところからじかに写す)
        let mut aside = 0;
        if dest != base {
            let alloc: Fn4 = core::mem::transmute(rd64(bs + BS_ALLOCATE_PAGES));
            let mut addr = dest;
            let st2 = alloc(ALLOCATE_ADDRESS, LOADER_DATA, size.div_ceil(4096), &mut addr as *mut usize as usize);
            // とれなければ (ファームウェアがブートサービスのあいだ使っている。QEMU の AAVMF は RAM の頭から 64 MiB の
            // あたり)、ExitBootServices のあとに上書きしてよいところ (ブートサービスとローダーのもの、空き) とだけ
            // 重なるなら、そのまま使う (Linux の EFI スタブも、ブートサービスのメモリは ExitBootServices で空いたとみる)。
            // 写す efi_enter はスタックを使わない。DTB とは重ならないこと。読み込まれた Image そのものがかかっていれば
            // (QEMU 11.2 の EDK2 は RAM の頭の近くに読む)、写しているあいだに自分を上書きするので、外に場所を取って、
            // そこへ写してから (enter_aside)
            let ovl = |a: usize, n: usize| a < dest + size && dest < a + n;
            if st2 != EFI_SUCCESS && (!reusable(buf, map_size, desc_size, dest, size) || (ovl(base, size) && !efientry::ASIDE) || (dtb != 0 && ovl(dtb, dtb_size))) {
                say(st, b"aios: cannot reserve memory for the kernel\n");
                return EFI_LOAD_ERROR;
            }
            if st2 != EFI_SUCCESS {
                say(st, b"aios: the kernel's place is boot services memory; taking it after ExitBootServices\n");
                if ovl(base, size) {
                    aside = outside(alloc, buf, map_size / desc_size, desc_size, dest, size);
                    if aside == 0 {
                        say(st, b"aios: no room to move the loaded image aside\n");
                        return EFI_LOAD_ERROR;
                    }
                }
            }
        }

        // 4. ExitBootServices (メモリマップの key が要る。変わっていたらもう一度)
        say(st, b"aios: exiting boot services\n");
        let mut ok = false;
        for _ in 0..4 {
            map_size = cap;
            if get_map(&mut map_size as *mut usize as usize, buf, &mut key as *mut usize as usize, &mut desc_size as *mut usize as usize, &mut ver as *mut u32 as usize) != EFI_SUCCESS {
                continue;
            }
            if exit(image, key) == EFI_SUCCESS {
                ok = true;
                break;
            }
        }
        if !ok {
            return EFI_LOAD_ERROR;
        }
        save_runtime_map(buf, map_size, desc_size);
        if dtb == 0 {
            save_memory(map_size / desc_size, |i| desc(buf, desc_size, i));
        }
        // もうファームウェアのブートサービスは使えない (ランタイムサービスは efirt.rs が呼ぶ)
        if aside != 0 {
            efientry::enter_aside(dest, aside, base, size, dtb, dtb_size)
        }
        efi_enter(dest, base, size, dtb, dtb_size)
    }
}
