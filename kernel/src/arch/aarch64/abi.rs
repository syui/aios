// CPU の種類でちがうユーザーとのきまり (Linux の arch/arm64/include/uapi/asm)
use crate::file::Stat;

/// uname の machine
pub const MACHINE: &[u8] = b"aarch64";
/// auxv の AT_PLATFORM (ELF_PLATFORM)
pub const PLATFORM: &[u8] = b"aarch64";
/// ELF の e_machine (EM_AARCH64)
pub const EM: u16 = 183;
/// 置いた番地を足すだけの再配置 (R_AARCH64_RELATIVE) の r_info
pub const R_RELATIVE: u64 = 1027;
/// AUDIT_ARCH_AARCH64 (EM_AARCH64 と、64 ビットと little endian の印)
pub const AUDIT_ARCH: u32 = 0xc000_00b7;

/// GPT の root の区画の種類 (Discoverable Partitions Specification の SD_GPT_ROOT_ARM64)
pub const GPT_ROOT: &[u8; 36] = b"B921B045-1DF0-41C3-AF44-4C6F280D3FAE";
/// 言わなければ、どのディスクにも書ける (block.rs の aios.disks)
pub const ONLY_ROOT_DISK: bool = false;

// open のフラグ: この 4 つだけが asm-generic とちがう
pub const O_DIRECTORY: u32 = 0o40000;
pub const O_NOFOLLOW: u32 = 0o100000;
pub const O_DIRECT: u32 = 0o200000;
/// 64 ビットのカーネルがいつも足す印
pub const O_LARGEFILE: u32 = 0o400000;

/// mmap の MAP_32BIT は x86 だけのもの
pub const MAP_32BIT: u64 = 0;

/// sigaltstack のいちばん小さい大きさ (これより小さければ ENOMEM)
pub const MINSIGSTKSZ: u64 = 5120;

/// struct epoll_event の大きさと data の場所 (x86_64 だけが詰めた 12 バイト)
pub const EPOLL_EVENT_SIZE: usize = 16;
pub const EPOLL_EVENT_DATA: usize = 8;

/// struct stat の大きさ (asm-generic/stat.h)
pub const STAT_SIZE: usize = 128;

// [lockless]
pub fn stat_bytes(s: &Stat) -> [u8; STAT_SIZE] {
    let mut b = [0u8; STAT_SIZE];
    b[0..8].copy_from_slice(&s.dev.to_le_bytes());
    b[8..16].copy_from_slice(&s.ino.to_le_bytes());
    b[16..20].copy_from_slice(&s.mode.to_le_bytes());
    b[20..24].copy_from_slice(&s.nlink.to_le_bytes());
    // ユーザーの namespace の中なら、中の番号で見せる
    b[24..28].copy_from_slice(&crate::ns::show_uid(s.uid).to_le_bytes());
    b[28..32].copy_from_slice(&crate::ns::show_gid(s.gid).to_le_bytes());
    b[32..40].copy_from_slice(&s.rdev.to_le_bytes());
    b[48..56].copy_from_slice(&s.size.to_le_bytes());
    b[56..60].copy_from_slice(&s.blksize.to_le_bytes()); // st_blksize
    b[64..72].copy_from_slice(&s.blocks.to_le_bytes()); // st_blocks
    let times = [(72, s.atime), (88, s.mtime), (104, s.ctime)];
    for (off, ns) in times {
        b[off..off + 8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
        b[off + 8..off + 16].copy_from_slice(&(ns % 1_000_000_000).to_le_bytes());
    }
    b
}
