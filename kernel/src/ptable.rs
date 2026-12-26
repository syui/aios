// ディスクの区画の表 (Linux の block/partitions の efi.c と msdos.c)
//
// GPT は、見出しと項目の並びの CRC をたしかめる。はじめの表がこわれていたら、ディスクの終わりの予備の表を使う (Linux は、起動の
// 引数に gpt とあるときだけ)。MBR は 4 つと、拡張区画の中の鎖 (5 番から)。区画の表のない FAT (USB メモリに多い) の、はじめの
// セクタの字を、区画の表と見まちがえない。
// 見つけたものをディスクに置くのは block.rs (add_disk、scan_first、rescan)
use crate::block::SECTOR;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// 区画の使いみち (GPT の種類の GUID か、MBR の種類の番号から)
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// Linux のファイルシステム (root を言われなければ、はじめのこれ)
    Root,
    /// ESP か FAT (/boot に)
    Boot,
    Other,
}

/// 表にある、区画のほかのこと (Linux の partition_meta_info)
#[derive(Clone, PartialEq)]
pub struct Info {
    /// PARTUUID (MBR は署名と番号、GPT は区画の GUID。なければ空)
    pub uuid: String,
    /// PARTNAME (GPT だけ)
    pub name: String,
    pub kind: Kind,
}

impl Info {
    pub const NONE: Info = Info { uuid: String::new(), name: String::new(), kind: Kind::Other };
}

/// 区画表の 1 つ (セクタは 512 バイト)
pub struct Found {
    pub start: u64,
    pub len: u64,
    pub num: usize,
    pub info: Info,
}

/// 区画の番号の上限 (Linux の DISK_MAX_PARTS)
pub const MAX: usize = 256;

/// ディスクのセクタから読む
pub type Read<'a> = &'a dyn Fn(u64, &mut [u8]) -> Result<(), i64>;

/// GUID の文字列 (xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx) をディスク上の並びに
const fn guid(s: &[u8; 36]) -> [u8; 16] {
    const fn hex(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => c - b'A' + 10,
        }
    }
    let mut raw = [0u8; 16];
    let (mut i, mut j) = (0, 0);
    while i < 36 {
        if s[i] == b'-' {
            i += 1;
            continue;
        }
        raw[j] = hex(s[i]) << 4 | hex(s[i + 1]);
        i += 2;
        j += 1;
    }
    swap_guid(raw)
}

/// GUID の並び (始めの 3 つは little endian) と文字列の並びを入れかえる (どちら向きにも使える)
const fn swap_guid(r: [u8; 16]) -> [u8; 16] {
    [r[3], r[2], r[1], r[0], r[5], r[4], r[7], r[6], r[8], r[9], r[10], r[11], r[12], r[13], r[14], r[15]]
}

const GPT_ESP: [u8; 16] = guid(b"C12A7328-F81F-11D2-BA4B-00A0C93EC93B");
/// Discoverable Partitions Specification の、この CPU の種類の root
const GPT_ROOT: [u8; 16] = guid(crate::arch::abi::GPT_ROOT);
const GPT_LINUX_FS: [u8; 16] = guid(b"0FC63DAF-8483-4772-8E79-3D69D8477DE4");

/// 保護の MBR の種類
const MBR_GPT: u8 = 0xee;

/// ディスクの区画の表を読む。sectors はディスクの大きさ (わからなければ u64::MAX)、spl は論理ブロックのセクタの数: 表の番号は
/// LBA (4 KiB の LBA のディスクは 8 セクタ: Linux も論理ブロックで数える)。はじめのセクタが読めなければ Err
pub fn scan(read: Read, sectors: u64, spl: u64) -> Result<Vec<Found>, i64> {
    let mut mbr = [0u8; SECTOR];
    read(0, &mut mbr)?;
    if mbr[510..] != [0x55, 0xaa] {
        return Ok(Vec::new());
    }
    let ent: [Entry; 4] = core::array::from_fn(|i| Entry::of(&mbr, i));
    if ent.iter().any(|e| e.kind == MBR_GPT) {
        // 保護の MBR は、LBA 1 から (Linux の pmbr_part_valid)。GPT がだめなら、区画はなし (msdos.c も、これには触らない)
        let p = ent.iter().find(|e| e.kind == MBR_GPT && e.start == 1);
        return Ok(p.map_or(Vec::new(), |p| gpt(read, sectors, spl, p.len)));
    }
    // 起動の印が 0 か 0x80 でなければ、区画の表ではない: 表のない FAT の、はじめのセクタなど
    if ent.iter().any(|e| e.boot & 0x7f != 0) {
        return Ok(Vec::new());
    }
    Ok(msdos(read, sectors, spl, &mbr, &ent))
}

/// MBR の項目 (start と len は LBA)
struct Entry {
    boot: u8,
    kind: u8,
    start: u64,
    len: u64,
}

impl Entry {
    fn of(b: &[u8; SECTOR], i: usize) -> Entry {
        let e = &b[446 + i * 16..462 + i * 16];
        let n = |at: usize| u32::from_le_bytes(e[at..at + 4].try_into().unwrap()) as u64;
        Entry { boot: e[0], kind: e[4], start: n(8), len: n(12) }
    }
    /// 拡張区画 (DOS、Windows、Linux)
    fn extended(&self) -> bool {
        matches!(self.kind, 0x05 | 0x0f | 0x85)
    }
}

/// MBR の区画。まちがった表 (カメラが書くものなど) の、ディスクより長いものは、終わりで切る
fn msdos(read: Read, sectors: u64, spl: u64, mbr: &[u8; SECTOR], ent: &[Entry; 4]) -> Vec<Found> {
    let sig = u32::from_le_bytes(mbr[440..444].try_into().unwrap());
    let mut out = Vec::new();
    let put = |out: &mut Vec<Found>, num: usize, start: u64, len: u64, kind: Option<u8>| {
        if start >= sectors || len == 0 {
            return;
        }
        let uuid = kind.map_or(String::new(), |_| format!("{:08x}-{:02x}", sig, num));
        let kind = match kind {
            Some(0x83) => Kind::Root,
            Some(0x0b | 0x0c | 0x0e | 0xef) => Kind::Boot,
            _ => Kind::Other,
        };
        out.push(Found { start, len: len.min(sectors - start), num, info: Info { uuid, name: String::new(), kind } });
    };
    let mut next = 5;
    let mut logical = Vec::new();
    for (i, e) in ent.iter().enumerate().filter(|(_, e)| e.len != 0) {
        let (start, len) = (e.start * spl, e.len * spl);
        if !e.extended() {
            put(&mut out, i + 1, start, len, Some(e.kind));
            continue;
        }
        // 拡張区画そのものは、はじめの 2 セクタだけ見せる (mkfs などで、中の鎖を消さないように)
        put(&mut out, i + 1, start, len.min(spl.max(2)), None);
        // 鎖: 1 つの表に、区画 (その表から数える) と、次の表 (拡張区画のはじめから数える)
        let (mut at, mut room, mut empty) = (start, len, 0);
        while next < MAX && empty < 100 {
            empty += 1;
            let mut b = [0u8; SECTOR];
            if at >= sectors || read(at, &mut b).is_err() || b[510..] != [0x55, 0xaa] {
                break;
            }
            let sub: [Entry; 4] = core::array::from_fn(|i| Entry::of(&b, i));
            for (k, e) in sub.iter().enumerate().filter(|(_, e)| e.len != 0 && !e.extended()) {
                let (off, size) = (e.start * spl, e.len * spl);
                // 3 つめと 4 つめには、ごみがあることがある
                if k >= 2 && (off + size > room || at + off < start || at + off + size > start + len) || next >= MAX {
                    continue;
                }
                put(&mut logical, next, at + off, size, Some(e.kind));
                next += 1;
                empty = 0;
            }
            let Some(e) = sub.iter().find(|e| e.len != 0 && e.extended()) else { break };
            (at, room) = (start + e.start * spl, e.len * spl);
        }
    }
    out.append(&mut logical);
    out
}

/// GPT の区画。pmbr は、保護の MBR の言う長さ (LBA)
fn gpt(read: Read, sectors: u64, spl: u64, pmbr: u64) -> Vec<Found> {
    // さいごの LBA (大きさがわからなければ、とても大きい)
    let last = (sectors / spl).saturating_sub(1);
    let table = match Gpt::read(read, 1, last, spl) {
        Some(g) => {
            if sectors != u64::MAX && Gpt::read(read, g.other, last, spl).is_none() {
                println!("GPT: Alternate GPT is invalid, using primary GPT.");
            }
            g.table
        }
        None => {
            // 予備: ディスクの終わりか、保護の MBR の終わり (小さいディスクの像を、大きなものに写したとき)
            let at = [last, pmbr].into_iter().filter(|&l| l > 1 && l <= last && sectors != u64::MAX);
            let Some(g) = at.into_iter().find_map(|l| Gpt::read(read, l, last, spl)) else {
                println!("GPT: both the primary and the alternate GPT are invalid: no partitions");
                return Vec::new();
            };
            println!("GPT: Primary GPT is invalid, using alternate GPT.");
            g.table
        }
    };
    let mut out = Vec::new();
    for (i, e) in table.as_chunks::<ENTRY>().0.iter().enumerate().take(MAX - 1) {
        let n = |at: usize| u64::from_le_bytes(e[at..at + 8].try_into().unwrap());
        let (first, end) = (n(32), n(40));
        let ty: [u8; 16] = e[0..16].try_into().unwrap();
        // (Linux の is_pte_valid。終わりがはじめより前のものは、長さが 0 より小さい)
        if ty == [0; 16] || first > last || end > last || end < first {
            continue;
        }
        let g = swap_guid(e[16..32].try_into().unwrap());
        let h = |r: core::ops::Range<usize>| g[r].iter().map(|c| format!("{:02x}", c)).collect::<String>();
        let kind = match ty {
            GPT_ROOT | GPT_LINUX_FS => Kind::Root,
            GPT_ESP => Kind::Boot,
            _ => Kind::Other,
        };
        let uuid = format!("{}-{}-{}-{}-{}", h(0..4), h(4..6), h(6..8), h(8..10), h(10..16));
        // 名前は UTF-16: 下の 8 ビットだけを、字でないものは ! に (Linux の utf16_le_to_7bit)
        let name = e[56..].iter().step_by(2).take_while(|&&c| c != 0).map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { '!' }).collect();
        out.push(Found { start: first * spl, len: (end - first + 1) * spl, num: i + 1, info: Info { uuid, name, kind } });
    }
    out
}

/// 項目の大きさ (Linux はこれだけを受けとる)
const ENTRY: usize = 128;
/// 項目の並びの上限 (Linux は KMALLOC_MAX_SIZE)
const TABLE_MAX: usize = 4 << 20;

/// 正しいとたしかめた表
struct Gpt {
    /// もう 1 つの見出しの LBA
    other: u64,
    table: Vec<u8>,
}

impl Gpt {
    /// LBA lba の見出しと、その項目の並び。どこかがおかしければ None (Linux の is_gpt_valid)
    fn read(read: Read, lba: u64, last: u64, spl: u64) -> Option<Gpt> {
        if lba == 0 || lba > last {
            return None;
        }
        let mut h = buf(spl as usize * SECTOR)?;
        read(lba * spl, &mut h).ok()?;
        let n4 = |at: usize| u32::from_le_bytes(h[at..at + 4].try_into().unwrap());
        let n8 = |at: usize| u64::from_le_bytes(h[at..at + 8].try_into().unwrap());
        let (size, crc) = (n4(12) as usize, n4(16));
        let (me, other, first, end, table) = (n8(24), n8(32), n8(40), n8(48), n8(72));
        let bytes = n4(80) as usize * n4(84) as usize;
        let sum = n4(88);
        if h[..8] != *b"EFI PART" || size < 92 || size > h.len() || n4(84) as usize != ENTRY || bytes > TABLE_MAX {
            return None;
        }
        if me != lba || first > last || end > last || end < first || table > last {
            return None;
        }
        h[16..20].fill(0);
        if crc32(&h[..size]) != crc {
            return None;
        }
        let mut t = buf(bytes.next_multiple_of(SECTOR))?;
        for (k, b) in t.chunks_mut(64 << 10).enumerate() {
            read(table * spl + (k * (64 << 10) / SECTOR) as u64, b).ok()?;
        }
        t.truncate(bytes);
        (crc32(&t) == sum).then_some(Gpt { other, table: t })
    }
}

/// 0 で埋めた n バイト (足りなければ None)
fn buf(n: usize) -> Option<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).ok()?;
    v.resize(n, 0);
    Some(v)
}

/// EFI の CRC32 (zlib と同じ)
fn crc32(b: &[u8]) -> u32 {
    const T: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let (mut c, mut k) = (i as u32, 0);
            while k < 8 {
                c = c >> 1 ^ if c & 1 != 0 { 0xedb8_8320 } else { 0 };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    !b.iter().fold(!0, |c, &x| T[(c as u8 ^ x) as usize] ^ c >> 8)
}
