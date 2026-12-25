// CPU の種類でちがうユーザーとのきまり (Linux の arch/x86/include/uapi/asm)
use crate::file::Stat;

/// uname の machine
pub const MACHINE: &[u8] = b"x86_64";
/// auxv の AT_PLATFORM (ELF_PLATFORM)
pub const PLATFORM: &[u8] = b"x86_64";
/// ELF の e_machine (EM_X86_64)
pub const EM: u16 = 62;
/// 置いた番地を足すだけの再配置 (R_X86_64_RELATIVE) の r_info
pub const R_RELATIVE: u64 = 8;
/// AUDIT_ARCH_X86_64 (EM_X86_64 と、64 ビットと little endian の印)
pub const AUDIT_ARCH: u32 = 0xc000_003e;

/// GPT の root の区画の種類 (Discoverable Partitions Specification の SD_GPT_ROOT_X86_64)
pub const GPT_ROOT: &[u8; 36] = b"4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709";
/// 言わなければ、root のあるディスクのほかには書かない (block.rs の aios.disks): PC には、ほかの OS のディスクがある
pub const ONLY_ROOT_DISK: bool = true;

// open のフラグ (asm-generic のまま)
pub const O_DIRECTORY: u32 = 0o200000;
pub const O_NOFOLLOW: u32 = 0o400000;
pub const O_DIRECT: u32 = 0o40000;
/// 64 ビットのカーネルがいつも足す印
pub const O_LARGEFILE: u32 = 0o100000;

/// mmap の MAP_32BIT (下から 2 GiB までに写す)
pub const MAP_32BIT: u64 = 0x40;

/// sigaltstack のいちばん小さい大きさ (これより小さければ ENOMEM)
pub const MINSIGSTKSZ: u64 = 2048;

/// struct epoll_event の大きさと data の場所 (詰めた 12 バイト)
pub const EPOLL_EVENT_SIZE: usize = 12;
pub const EPOLL_EVENT_DATA: usize = 4;

/// struct stat の大きさ
pub const STAT_SIZE: usize = 144;

// [lockless]
pub fn stat_bytes(s: &Stat) -> [u8; STAT_SIZE] {
    let mut b = [0u8; STAT_SIZE];
    b[0..8].copy_from_slice(&s.dev.to_le_bytes());
    b[8..16].copy_from_slice(&s.ino.to_le_bytes());
    b[16..24].copy_from_slice(&(s.nlink as u64).to_le_bytes());
    b[24..28].copy_from_slice(&s.mode.to_le_bytes());
    // ユーザーの namespace の中なら、中の番号で見せる
    b[28..32].copy_from_slice(&crate::ns::show_uid(s.uid).to_le_bytes());
    b[32..36].copy_from_slice(&crate::ns::show_gid(s.gid).to_le_bytes());
    b[40..48].copy_from_slice(&s.rdev.to_le_bytes());
    b[48..56].copy_from_slice(&s.size.to_le_bytes());
    b[56..64].copy_from_slice(&(s.blksize as u64).to_le_bytes());
    b[64..72].copy_from_slice(&s.blocks.to_le_bytes());
    let times = [(72, s.atime), (88, s.mtime), (104, s.ctime)];
    for (off, ns) in times {
        b[off..off + 8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
        b[off + 8..off + 16].copy_from_slice(&(ns % 1_000_000_000).to_le_bytes());
    }
    b
}
