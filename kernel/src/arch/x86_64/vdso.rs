// vDSO (時計を読むシステムコールを、カーネルに入らずに)。x86_64 のものはまだなく、auxv にも書かない: libc はシステムコールで読む
use super::memlayout::PGSIZE;

/// 置くところ (/proc/PID/maps の [vdso])
pub const VDSO_VA: usize = 0x7fff_f000_0000;
pub const VVAR_VA: usize = VDSO_VA - PGSIZE;

/// あるか
pub fn present() -> bool {
    false
}

pub fn set_real_off(_off: u64) {}

pub fn init() {}

pub fn map(_pt: &mut crate::vm::PageTable) -> Option<()> {
    None
}

/// ユーザーにカウンタを読ませる (rdtsc は、はじめから読める)
pub fn allow_counter() {}
